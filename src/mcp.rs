//! Newline JSON-RPC MCP server. Also accepts a Content-Length header frame
//! (any number of header lines, a blank line, then that many bytes).

use crate::engine::Engine;
use crate::groups::{EnvSwitches, Surface};
use crate::json::{self, Value};
use crate::waits::Waits;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// The project's AGENTS.md (or GEMINI.md fallback), watched by size and
/// modification time so an agent can change the `agent-tools` block mid-session.
struct AgentsFile {
    root: PathBuf,
    path: PathBuf,
    stamp: Option<(std::time::SystemTime, u64)>,
}

/// The file whose `agent-tools` block shapes the tool list: AGENTS.md, or
/// GEMINI.md when there is no AGENTS.md (`ready` reads the same file).
pub fn config_path(root: &Path) -> PathBuf {
    let a = root.join("AGENTS.md");
    if a.is_file() {
        a
    } else {
        let g = root.join("GEMINI.md");
        if g.is_file() {
            g
        } else {
            a
        }
    }
}

impl AgentsFile {
    fn new(root: &Path) -> AgentsFile {
        let path = config_path(root);
        let stamp = stamp(&path);
        AgentsFile {
            root: root.to_path_buf(),
            path,
            stamp,
        }
    }

    fn text(&self) -> Option<String> {
        std::fs::read_to_string(&self.path).ok()
    }

    /// True when the active file appeared, switched, vanished, or changed size or time.
    fn changed(&mut self) -> bool {
        let next = config_path(&self.root);
        let now = stamp(&next);
        if next == self.path && now == self.stamp {
            return false;
        }
        self.path = next;
        self.stamp = now;
        true
    }
}

fn stamp(path: &Path) -> Option<(std::time::SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

pub fn serve(
    storage: Option<PathBuf>,
    project: Option<PathBuf>,
    namespace: &str,
    switches: EnvSwitches,
) -> Result<(), String> {
    serve_with_options(storage, project, false, namespace, switches)
}

pub fn serve_with_options(
    storage: Option<PathBuf>,
    project: Option<PathBuf>,
    allow_home_root: bool,
    namespace: &str,
    switches: EnvSwitches,
) -> Result<(), String> {
    let opened = Engine::open_with_options(
        storage.as_deref(),
        project.as_deref(),
        allow_home_root,
        namespace,
    )?;
    let root = opened
        .project_root
        .clone()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let mut agents = AgentsFile::new(&root);
    let mut surface = Surface::resolve(&switches, agents.text().as_deref());
    let mut initialized = false;
    let waits = Arc::new(Waits::new_with_options(
        storage,
        project,
        allow_home_root,
        namespace,
    ));
    let engine = Arc::new(Mutex::new(opened));
    crate::house::spawn(engine.clone());
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let out: Shared = Arc::new(Mutex::new(io::stdout()));
    // Waits in flight, by request id (as JSON text), with their cancel flags.
    let pending: Pending = Arc::new(Mutex::new(Vec::new()));
    let mut threads: Vec<std::thread::JoinHandle<()>> = Vec::new();
    loop {
        let message = match read_frame(&mut reader) {
            Ok(Frame::Message(text)) => text,
            Ok(Frame::End) => break,
            Ok(Frame::Refused(id, code, why, unread)) => {
                // Not a message this server can use: say why and keep
                // serving. An oversized body is skipped, never stored.
                send(&out, &error_response(id, code, &why))?;
                if unread > 0 && skip_body(&mut reader, unread).is_err() {
                    break;
                }
                continue;
            }
            Ok(Frame::Fatal(code, why)) => {
                // Framing is desynchronized (e.g. duplicate Content-Length or
                // body larger than MAX_SKIP_BODY): emit error and close stream
                // so unread bytes cannot be smuggled as a subsequent request.
                send(&out, &error_response(Value::Null, code, &why))?;
                break;
            }
            Err(err) => return Err(err.to_string()),
        };
        threads.retain(|thread| !thread.is_finished());
        if message.trim().is_empty() {
            continue;
        }
        let parsed = match json::parse(&message) {
            Ok(value) => value,
            Err(err) => {
                let _ = send(&out, &error_response(Value::Null, -32700, &err));
                continue;
            }
        };
        if !matches!(parsed, Value::Object(_)) {
            let _ = send(
                &out,
                &error_response(
                    Value::Null,
                    -32600,
                    "JSON-RPC request must be a JSON object",
                ),
            );
            continue;
        }
        if let Some(raw_id) = parsed.get("id") {
            if !is_valid_jsonrpc_id(raw_id) {
                let _ = send(
                    &out,
                    &error_response(
                        Value::Null,
                        -32600,
                        "Invalid Request: id must be a string, number, or null",
                    ),
                );
                continue;
            }
        }
        let id = parsed.get("id").cloned().unwrap_or(Value::Null);
        let method = parsed.get("method").and_then(Value::as_str).unwrap_or("");
        let is_note = parsed.get("id").is_none();
        // Pick up an edited agent-tools block before answering; tell the
        // client to refetch the list when the exposed tools changed.
        if initialized && agents.changed() {
            let next = Surface::resolve(&switches, agents.text().as_deref());
            let moved = next.exposed_names() != surface.exposed_names();
            surface = next;
            if moved {
                send(
                    &out,
                    &json::obj(vec![
                        ("jsonrpc", json::s("2.0")),
                        ("method", json::s("notifications/tools/list_changed")),
                    ]),
                )?;
            }
        }
        if method == "initialize" {
            initialized = true;
        }
        let response = match method {
            "initialize" => Some(ok(id, initialize(&surface))),
            "notifications/initialized" | "initialized" => None,
            "notifications/cancelled" => {
                let target = parsed
                    .get("params")
                    .and_then(|params| params.get("requestId"))
                    .map(json::dumps);
                if let (Some(target), Ok(pending)) = (target, pending.lock()) {
                    for (key, flag) in pending.iter() {
                        if *key == target {
                            flag.store(true, Ordering::SeqCst);
                        }
                    }
                }
                None
            }
            "tools/list" => {
                let engine = engine.lock().map_err(|err| err.to_string())?;
                Some(ok(id, tools_list_for(&engine, &surface)))
            }
            "tools/call" => {
                let params = parsed
                    .get("params")
                    .cloned()
                    .unwrap_or(Value::Object(vec![]));
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let arguments = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or(Value::Object(vec![]));
                match surface.refusal(&name) {
                    Some(refusal) => {
                        let refusal = crate::names::prefixed(&refusal, &crate::names::prefix());
                        Some(ok(id, content(&refusal, true)))
                    }
                    None if crate::engine::blocks(&name, &arguments) => {
                        if waits.admit() {
                            threads.push(spawn_wait(&waits, &out, &pending, id, name, arguments));
                            None
                        } else {
                            Some(ok(id, content(&Waits::refusal(), true)))
                        }
                    }
                    None => {
                        let mut engine = engine.lock().map_err(|err| err.to_string())?;
                        let result = reply(adapted(engine.call(&name, &arguments), Some(&surface)));
                        Some(ok(
                            id,
                            if name == "status" && surface.configured() {
                                with_groups(result, &surface)
                            } else {
                                result
                            },
                        ))
                    }
                }
            }
            "ping" => Some(ok(id, Value::Object(vec![]))),
            _ if is_note => None,
            _ => Some(error_response(id, -32601, "method not found")),
        };
        if let Some(response) = response {
            send(&out, &response)?;
        }
    }
    // The client closed stdin: let the waits in flight answer (each ends by
    // its capped timeout) before the process exits.
    for thread in threads {
        let _ = thread.join();
    }
    Ok(())
}

type Shared = Arc<Mutex<io::Stdout>>;
type Pending = Arc<Mutex<Vec<(String, Arc<AtomicBool>)>>>;

/// Runs a waiting call on its own thread and engine, so the read loop keeps
/// answering other calls. A cancelled call gets no response, as MCP asks.
fn spawn_wait(
    waits: &Arc<Waits>,
    out: &Shared,
    pending: &Pending,
    id: Value,
    name: String,
    arguments: Value,
) -> std::thread::JoinHandle<()> {
    let flag = Arc::new(AtomicBool::new(false));
    let key = json::dumps(&id);
    if let Ok(mut pending) = pending.lock() {
        pending.push((key.clone(), flag.clone()));
    }
    let (waits, out, pending) = (waits.clone(), out.clone(), pending.clone());
    std::thread::spawn(move || {
        let result = reply(adapted(waits.run(&name, &arguments, flag.clone()), None));
        if let Ok(mut pending) = pending.lock() {
            pending.retain(|(item, held)| !(item == &key && Arc::ptr_eq(held, &flag)));
        }
        if !flag.load(Ordering::SeqCst) {
            let _ = send(&out, &ok(id, result));
        }
    })
}

fn send(out: &Shared, value: &Value) -> Result<(), String> {
    let mut stdout = out.lock().map_err(|err| err.to_string())?;
    write_frame(&mut *stdout, value)
}

fn initialize(surface: &Surface) -> Value {
    let mut result = json::obj(vec![
        ("protocolVersion", json::s("2024-11-05")),
        (
            "capabilities",
            json::obj(vec![(
                "tools",
                json::obj(vec![("listChanged", json::b(true))]),
            )]),
        ),
        (
            "serverInfo",
            json::obj(vec![
                ("name", json::s("coordinationhub")),
                ("version", json::s(crate::VERSION)),
            ]),
        ),
    ]);
    if let Value::Object(pairs) = &mut result {
        let mut text = if surface.configured() {
            surface.instructions()
        } else {
            String::new()
        };
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(WHEN_TO_USE);
        let text = crate::names::prefixed(&text, &crate::names::prefix());
        pairs.push(("instructions".into(), json::s(text)));
    }
    result
}

/// When the hub applies, in the server instructions every client reads.
pub const WHEN_TO_USE: &str = "Locks matter when several agents edit one working tree; with a git worktree each they do nothing. Heartbeat and hand_back matter always: any call with your agent_id counts as a heartbeat, and hand_back saves your final report so it survives a restart (the lead reads it with get_hand_backs).";

/// Every tool, as listed with neither group switch set.
pub fn tools_list(engine: &Engine) -> Value {
    tools_list_for(engine, &Surface::all())
}

/// The tools `surface` exposes, in the default order.
pub fn tools_list_for(engine: &Engine, surface: &Surface) -> Value {
    let mut tools = Vec::new();
    for (name, schema) in &engine.schema.tools {
        if surface.allows(name) {
            tools.push(tool_entry(name, schema));
        }
    }
    let prefix = crate::names::prefix();
    if !prefix.is_empty() {
        for tool in tools.iter_mut() {
            if let Value::Object(pairs) = tool {
                for (key, item) in pairs.iter_mut() {
                    if key == "description" {
                        if let Value::String(text) = item {
                            *text = crate::names::prefixed(text, &prefix);
                        }
                    }
                }
            }
        }
    }
    if surface.allows("who") {
        tools.push(who_tool());
    }
    json::obj(vec![("tools", json::arr(tools))])
}

/// `status` with the switches set: the exposed tool count and the active
/// groups on one line.
fn with_groups(result: Value, surface: &Surface) -> Value {
    let (text, is_error) = match (
        result
            .get("content")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("text"))
            .and_then(Value::as_str),
        result.get("isError").and_then(Value::as_bool),
    ) {
        (Some(text), Some(false)) => (text.to_string(), false),
        _ => return result,
    };
    let Ok(Value::Object(mut pairs)) = json::parse(&text) else {
        return result;
    };
    for (key, value) in pairs.iter_mut() {
        if key == "tools" {
            *value = json::i(surface.exposed() as i64);
        }
    }
    pairs.push(("tool_groups".into(), json::s(surface.active_groups())));
    if !surface.warnings().is_empty() {
        pairs.push((
            "tool_groups_warning".into(),
            json::s(surface.warnings().join("\n")),
        ));
    }
    content(&json::dumps_tight(&Value::Object(pairs)), is_error)
}

fn tool_entry(name: &str, schema: &Value) -> Value {
    let mut entry = tool_entry_plain(name, schema);
    if crate::engine::READ_ONLY_TOOLS.contains(&name) {
        if let Value::Object(pairs) = &mut entry {
            pairs.push((
                "annotations".into(),
                json::obj(vec![("readOnlyHint", json::b(true))]),
            ));
        }
    }
    entry
}

fn tool_entry_plain(name: &str, schema: &Value) -> Value {
    json::obj(vec![
        ("name", json::s(name)),
        (
            "description",
            schema
                .get("description")
                .cloned()
                .unwrap_or_else(|| json::s("")),
        ),
        (
            "inputSchema",
            schema
                .get("parameters")
                .cloned()
                .unwrap_or_else(|| json::obj(vec![("type", json::s("object"))])),
        ),
    ])
}

fn who_tool() -> Value {
    json::obj(vec![
        ("name", json::s("who")),
        ("description", json::s("Start here when you join or pick new work: one compact call shows who owns which task, file lock and work area. claim reserves an area (a directory, feature or task id) so others keep out of it; release and handoff end or pass it on.")),
        ("inputSchema", json::obj(vec![
            ("type", json::s("object")),
            ("properties", json::obj(vec![
                ("action", json::obj(vec![("type", json::s("string")), ("enum", json::arr(vec![json::s("status"), json::s("claim"), json::s("release"), json::s("handoff")])), ("description", json::s("status (default), claim, release, or handoff"))])),
                ("agent_id", json::obj(vec![("type", json::s("string")), ("description", json::s("Agent acting or being described"))])),
                ("area", json::obj(vec![("type", json::s("string")), ("description", json::s("Task id, path, or area name"))])),
                ("to_agent_id", json::obj(vec![("type", json::s("string")), ("description", json::s("Recipient for handoff"))])),
                ("ttl", json::obj(vec![("type", json::s("number")), ("description", json::s("Claim lifetime in seconds. Heartbeats refresh it. Default 600."))])),
                ("note", json::obj(vec![("type", json::s("string")), ("description", json::s("Short note stored with the claim"))])),
            ])),
        ])),
    ])
}

/// A call's result fitted to this session (see `names::adapt`).
fn adapted(result: Result<Value, String>, surface: Option<&Surface>) -> Result<Value, String> {
    match result {
        Ok(mut value) => {
            crate::names::adapt(&mut value, surface);
            Ok(value)
        }
        Err(err) => {
            let err = match surface {
                Some(surface) => crate::names::without_hidden(&err, surface),
                None => err,
            };
            Err(crate::names::prefixed(&err, &crate::names::prefix()))
        }
    }
}

fn reply(result: Result<Value, String>) -> Value {
    match result {
        // Compact JSON: agents parse it, and indentation only costs tokens.
        Ok(value) => content(&json::dumps_tight(&value), false),
        Err(err) if err.starts_with("Input validation error:") => content(&err, true),
        Err(err) => content(&format!("Error: {err}"), true),
    }
}

fn content(text: &str, is_error: bool) -> Value {
    json::obj(vec![
        (
            "content",
            json::arr(vec![json::obj(vec![
                ("type", json::s("text")),
                ("text", json::s(text)),
            ])]),
        ),
        ("isError", json::b(is_error)),
    ])
}

fn ok(id: Value, result: Value) -> Value {
    json::obj(vec![
        ("jsonrpc", json::s("2.0")),
        ("id", id),
        ("result", result),
    ])
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json::obj(vec![
        ("jsonrpc", json::s("2.0")),
        ("id", id),
        (
            "error",
            json::obj(vec![("code", json::i(code)), ("message", json::s(message))]),
        ),
    ])
}

/// The largest message the stdio server reads, in bytes: the same cap as
/// an HTTP `/call` body.
pub const MAX_FRAME: usize = crate::http::MAX_BODY;

/// The longest header line and the most header lines of one
/// `Content-Length` frame.
const MAX_HEADER_LINE: usize = 8 * 1024;
const MAX_HEADER_LINES: usize = 32;

/// Maximum prefix bytes kept when draining an oversized MCP frame so a
/// primitive top-level `"id"` can be echoed in the `-32600` error reply (`C2-CB-1`).
const MAX_ID_PREFIX_BYTES: usize = 8 * 1024;

/// Returns `true` when `v` is a valid JSON-RPC 2.0 §4.1 `id` value (string,
/// finite number, or null — never an object, array, or boolean).
fn is_valid_jsonrpc_id(v: &Value) -> bool {
    match v {
        Value::Null | Value::Int(_) | Value::String(_) => true,
        Value::Float(f) => f.is_finite(),
        Value::Bool(_) | Value::Array(_) | Value::Object(_) => false,
    }
}

/// Extract a primitive top-level `"id"` (string or finite number, NEVER an
/// object/array/bool/null) from a truncated JSON-RPC prefix without recursion.
fn extract_top_level_primitive_id(raw: &[u8]) -> Option<Value> {
    let b = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    let skip_ws = |i: &mut usize| {
        while matches!(b.get(*i), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            *i += 1;
        }
    };
    let scan_str = |mut i: usize| -> Option<usize> {
        if b.get(i) != Some(&b'"') {
            return None;
        }
        i += 1;
        while i < b.len() {
            match b[i] {
                b'"' => return Some(i + 1),
                b'\\' => i += 2,
                _ => i += 1,
            }
        }
        None
    };

    let mut i = 0usize;
    skip_ws(&mut i);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;
    loop {
        skip_ws(&mut i);
        if b.get(i) != Some(&b'"') {
            return None;
        }
        let key_end = scan_str(i)?;
        let key_raw = &b[i..key_end];
        let is_id_key = key_raw == b"\"id\""
            || (key_raw.len() <= 64
                && key_raw.contains(&b'\\')
                && std::str::from_utf8(key_raw)
                    .ok()
                    .and_then(|s| json::parse(s).ok())
                    .is_some_and(|v| matches!(v, Value::String(ref k) if k == "id")));
        i = key_end;
        skip_ws(&mut i);
        if b.get(i) != Some(&b':') {
            return None;
        }
        i += 1;
        skip_ws(&mut i);
        let first = *b.get(i)?;
        if is_id_key {
            if first == b'"' {
                let end = scan_str(i)?;
                let mut after = end;
                skip_ws(&mut after);
                if after < b.len() && !matches!(b[after], b',' | b'}') {
                    return None;
                }
                let s = std::str::from_utf8(&b[i..end]).ok()?;
                let val = json::parse(s).ok()?;
                return matches!(val, Value::String(_)).then_some(val);
            }
            if first == b'-' || first.is_ascii_digit() {
                let start = i;
                while i < b.len()
                    && (b[i].is_ascii_digit() || matches!(b[i], b'-' | b'+' | b'.' | b'e' | b'E'))
                {
                    i += 1;
                }
                if i >= b.len() || !matches!(b[i], b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}') {
                    return None;
                }
                let s = std::str::from_utf8(&b[start..i]).ok()?;
                let val = json::parse(s).ok()?;
                return match val {
                    Value::Int(_) => Some(val),
                    Value::Float(f) if f.is_finite() => Some(val),
                    _ => None,
                };
            }
            return None;
        }
        let mut depth = 0usize;
        loop {
            match *b.get(i)? {
                b'"' => i = scan_str(i)?,
                b'{' | b'[' => {
                    depth += 1;
                    i += 1;
                }
                b'}' | b']' if depth > 0 => {
                    depth -= 1;
                    i += 1;
                }
                b',' | b'}' if depth == 0 => break,
                b']' if depth == 0 => return None,
                _ => i += 1,
            }
        }
        if b[i] == b'}' {
            return None;
        }
        i += 1;
    }
}

/// What `read_frame` found on the stream.
#[derive(Debug, PartialEq)]
pub enum Frame {
    /// One message, as text.
    Message(String),
    /// Something that is not a usable message: extracted primitive request `id`
    /// (or `Value::Null`), the JSON-RPC error code, what is wrong, and how many
    /// body bytes the client announced that are still unread (the caller answers
    /// first, then skips them).
    Refused(Value, i64, String, u64),
    /// A framing violation that desynchronizes the stream (duplicate
    /// Content-Length or body exceeding `MAX_SKIP_BODY`): emit the error
    /// and close the stream so remaining bytes cannot be smuggled.
    Fatal(i64, String),
    /// The client closed the stream.
    End,
}

enum Line {
    Text(Vec<u8>),
    TooLong(Option<Value>),
    End,
}

/// One line of at most `cap` bytes, the line feed included. A longer line
/// keeps only the first `MAX_ID_PREFIX_BYTES` to recover a primitive `"id"`
/// while draining the rest in constant memory.
fn read_line(reader: &mut impl BufRead, cap: usize) -> io::Result<Line> {
    let mut line = Vec::new();
    let mut prefix = Vec::new();
    let mut too_long = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if available.is_empty() {
            return Ok(if too_long {
                Line::TooLong(extract_top_level_primitive_id(&prefix))
            } else if line.is_empty() {
                Line::End
            } else {
                Line::Text(line)
            });
        }
        let nl = available.iter().position(|byte| *byte == b'\n');
        let (take, done) = match nl {
            Some(at) => (at + 1, true),
            None => (available.len(), false),
        };
        let content_len = nl.unwrap_or(take);
        if !too_long {
            if line.len() + take > cap {
                too_long = true;
                let keep = line.len().min(MAX_ID_PREFIX_BYTES);
                prefix.extend_from_slice(&line[..keep]);
                if prefix.len() < MAX_ID_PREFIX_BYTES {
                    let need = (MAX_ID_PREFIX_BYTES - prefix.len()).min(content_len);
                    prefix.extend_from_slice(&available[..need]);
                }
                line = Vec::new();
            } else {
                line.extend_from_slice(&available[..take]);
            }
        } else if prefix.len() < MAX_ID_PREFIX_BYTES {
            let need = (MAX_ID_PREFIX_BYTES - prefix.len()).min(content_len);
            prefix.extend_from_slice(&available[..need]);
        }
        reader.consume(take);
        if done {
            return Ok(if too_long {
                Line::TooLong(extract_top_level_primitive_id(&prefix))
            } else {
                Line::Text(line)
            });
        }
    }
}

/// Reads one message: a line of JSON, or a `Content-Length` frame (header
/// lines in any order up to a blank line, then exactly that many bytes).
/// Nothing larger than `MAX_FRAME` is ever allocated.
pub fn read_frame(reader: &mut impl BufRead) -> io::Result<Frame> {
    let first = match read_line(reader, MAX_FRAME)? {
        Line::End => return Ok(Frame::End),
        Line::TooLong(id) => {
            return Ok(Frame::Refused(
                id.unwrap_or(Value::Null),
                -32600,
                format!("message is longer than {MAX_FRAME} bytes; send a smaller request"),
                0,
            ))
        }
        Line::Text(line) => line,
    };
    if !is_header(&first) {
        return Ok(match String::from_utf8(first) {
            Ok(text) => Frame::Message(text),
            Err(_) => Frame::Refused(Value::Null, -32700, "message is not UTF-8".into(), 0),
        });
    }
    // A header block: every line up to the blank one.
    let mut length: Option<Result<usize, (String, bool)>> = None;
    let mut duplicate_length = false;
    let mut line = first;
    for _ in 0..MAX_HEADER_LINES {
        let text = String::from_utf8_lossy(&line);
        let text = text.trim();
        if text.is_empty() {
            if duplicate_length {
                return Ok(Frame::Fatal(
                    -32600,
                    "content-length header appears more than once; closing desynchronized stream"
                        .into(),
                ));
            }
            return match length {
                Some(Ok(len)) => read_body(reader, len),
                Some(Err((why, true))) => Ok(Frame::Fatal(-32600, why)),
                Some(Err((why, false))) => Ok(Frame::Refused(Value::Null, -32600, why, 0)),
                None => Ok(Frame::Refused(
                    Value::Null,
                    -32600,
                    "frame has header lines but no Content-Length; send Content-Length: <bytes>, a blank line, then the JSON".into(),
                    0,
                )),
            };
        }
        if let Some((name, value)) = text.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                if length.is_some() {
                    duplicate_length = true;
                } else {
                    let value = value.trim();
                    length = Some(
                        if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
                            value.parse::<usize>().map_err(|_| {
                                (
                                    format!(
                                        "Content-Length {value} is larger than the {MAX_FRAME} bytes a frame may have"
                                    ),
                                    true,
                                )
                            })
                        } else {
                            Err((
                                format!(
                                    "Content-Length must be a whole number of bytes (got {})",
                                    json::dumps(&json::s(
                                        value.chars().take(40).collect::<String>()
                                    ))
                                ),
                                false,
                            ))
                        },
                    );
                }
            }
        }
        line = match read_line(reader, MAX_HEADER_LINE)? {
            Line::End => return Ok(Frame::End),
            Line::TooLong(_) => {
                return Ok(Frame::Refused(
                    Value::Null,
                    -32600,
                    format!("frame header line is longer than {MAX_HEADER_LINE} bytes"),
                    0,
                ))
            }
            Line::Text(line) => line,
        };
    }
    Ok(Frame::Refused(
        Value::Null,
        -32600,
        format!("frame has more than {MAX_HEADER_LINES} header lines"),
        0,
    ))
}

/// `Name: value` with a name of letters and hyphens. JSON never starts
/// that way, so a line of JSON is never taken for a header.
fn is_header(line: &[u8]) -> bool {
    let Some(colon) = line.iter().position(|byte| *byte == b':') else {
        return false;
    };
    colon > 0
        && line[..colon]
            .iter()
            .all(|byte| byte.is_ascii_alphabetic() || *byte == b'-')
}

/// Maximum oversized Content-Length body drained before refusing without
/// blocking stdin indefinitely (protects against multi-GB/TB DoS headers).
const MAX_SKIP_BODY: usize = 4 * MAX_FRAME;

fn read_body(reader: &mut impl BufRead, len: usize) -> io::Result<Frame> {
    if len > MAX_FRAME {
        let msg = format!(
            "Content-Length {len} is larger than the {MAX_FRAME} bytes a frame may have; send a smaller request"
        );
        if len > MAX_SKIP_BODY {
            return Ok(Frame::Fatal(-32600, msg));
        }
        let want = len.min(MAX_ID_PREFIX_BYTES);
        let mut prefix = Vec::with_capacity(want);
        let mut chunk = [0_u8; 2048];
        while prefix.len() < want {
            let take = (want - prefix.len()).min(chunk.len());
            match reader.read(&mut chunk[..take]) {
                Ok(0) => break,
                Ok(n) => prefix.extend_from_slice(&chunk[..n]),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
        let id = extract_top_level_primitive_id(&prefix).unwrap_or(Value::Null);
        let unread = len.saturating_sub(prefix.len()) as u64;
        return Ok(Frame::Refused(id, -32600, msg, unread));
    }
    let mut buf = vec![0_u8; len];
    match reader.read_exact(&mut buf) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(Frame::End),
        Err(err) => return Err(err),
    }
    Ok(match String::from_utf8(buf) {
        Ok(text) => Frame::Message(text),
        Err(_) => Frame::Refused(Value::Null, -32700, "frame body is not UTF-8".into(), 0),
    })
}

/// Reads and drops `bytes` of an oversized body, without holding them, so
/// the next frame starts where it should.
pub fn skip_body(reader: &mut impl BufRead, bytes: u64) -> io::Result<()> {
    let capped = bytes.min(MAX_SKIP_BODY as u64);
    io::copy(&mut reader.by_ref().take(capped), &mut io::sink()).map(|_| ())
}

fn write_frame(out: &mut impl Write, value: &Value) -> Result<(), String> {
    out.write_all(json::dumps(value).as_bytes())
        .map_err(|e| e.to_string())?;
    out.write_all(b"\n").map_err(|e| e.to_string())?;
    out.flush().map_err(|e| e.to_string())
}

pub fn schemas_for_http(engine: &Engine) -> Value {
    let tools: Vec<Value> = engine
        .schema
        .tools
        .iter()
        .map(|(_, schema)| schema.clone())
        .collect();
    json::obj(vec![
        ("tools", json::arr(tools)),
        ("tools_version", json::s(&engine.schema.tools_version)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_file_falls_back_to_gemini_md_and_tracks_switches() {
        let dir = std::env::temp_dir().join(format!("chub-gemini-md-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut agents = AgentsFile::new(&dir);
        assert!(agents.text().is_none());

        std::fs::write(
            dir.join("GEMINI.md"),
            "```agent-tools\ncoordinationhub: tools core\n```\n",
        )
        .unwrap();
        assert!(
            agents.changed(),
            "mid-session GEMINI.md should trigger change"
        );
        assert!(agents
            .text()
            .is_some_and(|t| t.contains("coordinationhub: tools core")));

        std::fs::write(
            dir.join("AGENTS.md"),
            "```agent-tools\ncoordinationhub: disable spawn\n```\n",
        )
        .unwrap();
        assert!(
            agents.changed(),
            "AGENTS.md should take precedence over GEMINI.md"
        );
        assert!(agents
            .text()
            .is_some_and(|t| t.contains("coordinationhub: disable spawn")));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
