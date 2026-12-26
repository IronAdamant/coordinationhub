//! COORDINATIONHUB_TOOLS / COORDINATIONHUB_DISABLE on the MCP stdio surface.

use coordinationhub::groups::GROUPS;
use coordinationhub::json::{self, Value};
use std::io::Write;
use std::process::{Command, Output, Stdio};

/// The 50 tools of 0.8.0, `who`, the three handoff tools added in 1.1.0,
/// `hand_back` and `get_hand_backs` added in 1.4.0, the six `seals`
/// tools added in 1.5.0, `validate_wave` + `seam_defect` added in 1.7.0,
/// and `session_outcome` + `check_scope_expansion` + `wave_barrier`.
const TOTAL: usize = 67;

/// Run `serve-mcp` with the given switches; send initialize, tools/list and
/// the given tool calls; return every reply line.
fn session(env: &[(&str, &str)], calls: &[(&str, Value)]) -> (Output, Vec<Value>) {
    session_with(env, None, calls)
}

/// A folder no other test has. The clock alone is not enough: tests run on
/// several threads, and where the clock ticks in microseconds (macOS on
/// Intel) two of them got the same name, so one read the other's AGENTS.md.
fn scratch() -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let base = std::env::temp_dir().join(format!(
        "chub-groups-{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(base.join("project")).unwrap();
    base
}

/// Like `session`, with an AGENTS.md written to the project root first.
fn session_with(
    env: &[(&str, &str)],
    agents_md: Option<&str>,
    calls: &[(&str, Value)],
) -> (Output, Vec<Value>) {
    let base = scratch();
    if let Some(text) = agents_md {
        std::fs::write(base.join("project").join("AGENTS.md"), text).unwrap();
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_coordinationhub"));
    command
        .arg("serve-mcp")
        .arg("--storage-dir")
        .arg(base.join("store"))
        .arg("--project-root")
        .arg(base.join("project"))
        .env_remove("COORDINATIONHUB_TOOLS")
        .env_remove("COORDINATIONHUB_DISABLE")
        .env("COORDINATIONHUB_HOUSEKEEPING", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        let mut lines = vec![
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.to_string(),
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#.to_string(),
        ];
        for (index, (tool, args)) in calls.iter().enumerate() {
            lines.push(json::dumps(&json::obj(vec![
                ("jsonrpc", json::s("2.0")),
                ("id", json::i(index as i64 + 3)),
                ("method", json::s("tools/call")),
                (
                    "params",
                    json::obj(vec![("name", json::s(*tool)), ("arguments", args.clone())]),
                ),
            ])));
        }
        // A server that exits at startup closes stdin; ignore that error.
        let _ = stdin.write_all((lines.join("\n") + "\n").as_bytes());
    }
    let out = child.wait_with_output().unwrap();
    let replies = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|line| json::parse(line).unwrap())
        .collect();
    (out, replies)
}

fn names(replies: &[Value]) -> Vec<String> {
    replies[1]
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .map(|tool| {
            tool.get("name")
                .and_then(Value::as_str)
                .unwrap()
                .to_string()
        })
        .collect()
}

fn group(name: &str) -> Vec<String> {
    GROUPS
        .iter()
        .find(|(g, _)| *g == name)
        .unwrap()
        .1
        .iter()
        .map(|tool| tool.to_string())
        .collect()
}

fn sorted(mut items: Vec<String>) -> Vec<String> {
    items.sort();
    items
}

fn tool_text(reply: &Value) -> (String, bool) {
    let result = reply.get("result").unwrap();
    let text = result
        .get("content")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(|item| item.get("text"))
        .and_then(Value::as_str)
        .unwrap()
        .to_string();
    (
        text,
        result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    )
}

#[test]
fn groups_cover_every_tool_once() {
    let (_, replies) = session(&[], &[]);
    let listed = sorted(names(&replies));
    let grouped: Vec<String> = GROUPS
        .iter()
        .flat_map(|(_, tools)| tools.iter().map(|t| t.to_string()))
        .collect();
    assert_eq!(grouped.len(), TOTAL);
    assert_eq!(sorted(grouped), listed);
}

#[test]
fn default_listing_is_unchanged() {
    let (_, plain) = session(&[], &[]);
    let (_, blank) = session(
        &[
            ("COORDINATIONHUB_TOOLS", "  "),
            ("COORDINATIONHUB_DISABLE", ""),
        ],
        &[],
    );
    assert_eq!(names(&plain).len(), TOTAL);
    assert_eq!(names(&plain).last().map(String::as_str), Some("who"));
    // Unswitched, the instructions say only when the hub applies.
    assert_eq!(
        plain[0]
            .get("result")
            .unwrap()
            .get("instructions")
            .and_then(Value::as_str),
        Some(coordinationhub::mcp::WHEN_TO_USE)
    );
    // Blank switches count as unset: same bytes.
    assert_eq!(json::dumps(&plain[0]), json::dumps(&blank[0]));
    assert_eq!(json::dumps(&plain[1]), json::dumps(&blank[1]));
}

#[test]
fn tools_allowlist_by_group_and_by_name() {
    let (_, replies) = session(&[("COORDINATIONHUB_TOOLS", " Locks , TASKS ")], &[]);
    let mut want = group("core");
    want.extend(group("locks"));
    want.extend(group("tasks"));
    assert_eq!(sorted(names(&replies)), sorted(want));
    let (_, replies) = session(
        &[("COORDINATIONHUB_TOOLS", "acquire_lock,send_message")],
        &[],
    );
    let mut want = group("core");
    want.push("acquire_lock".into());
    want.push("send_message".into());
    assert_eq!(sorted(names(&replies)), sorted(want));
    let (_, replies) = session(&[("COORDINATIONHUB_TOOLS", "all")], &[]);
    assert_eq!(names(&replies).len(), TOTAL);
}

#[test]
fn disable_by_group_and_by_name_after_the_allowlist() {
    let (_, replies) = session(&[("COORDINATIONHUB_DISABLE", "spawn,diagnostics")], &[]);
    let listed = names(&replies);
    assert_eq!(
        listed.len(),
        TOTAL - group("spawn").len() - group("diagnostics").len()
    );
    assert!(!listed.iter().any(|name| group("spawn").contains(name)));
    let (_, replies) = session(&[("COORDINATIONHUB_DISABLE", "who")], &[]);
    assert_eq!(names(&replies).len(), TOTAL - 1);
    assert!(!names(&replies).contains(&"who".to_string()));
    let (_, replies) = session(
        &[
            ("COORDINATIONHUB_TOOLS", "locks,tasks"),
            ("COORDINATIONHUB_DISABLE", "who,tasks"),
        ],
        &[],
    );
    let mut want = group("core");
    want.extend(group("locks").into_iter().filter(|tool| tool != "who"));
    assert_eq!(sorted(names(&replies)), sorted(want));
}

#[test]
fn a_disabled_tool_says_how_to_enable_it() {
    let (_, replies) = session(
        &[("COORDINATIONHUB_DISABLE", "locks")],
        &[(
            "acquire_lock",
            json::obj(vec![
                ("document_path", json::s("a.md")),
                ("agent_id", json::s("x")),
            ]),
        )],
    );
    let (text, is_error) = tool_text(&replies[2]);
    assert!(is_error);
    assert_eq!(
        text,
        r#"tool "acquire_lock" is disabled (group "locks") by COORDINATIONHUB_DISABLE; remove "locks" from it to enable"#
    );
    let (_, replies) = session(
        &[("COORDINATIONHUB_TOOLS", "tasks")],
        &[("send_message", json::obj(vec![]))],
    );
    let (text, is_error) = tool_text(&replies[2]);
    assert!(is_error);
    assert_eq!(
        text,
        r#"tool "send_message" is disabled (group "messages") by COORDINATIONHUB_TOOLS; add "messages" to it to enable"#
    );
}

#[test]
fn active_groups_are_reported_once_switched() {
    let (_, replies) = session(
        &[("COORDINATIONHUB_TOOLS", "locks")],
        &[("status", json::obj(vec![]))],
    );
    let instructions = replies[0]
        .get("result")
        .unwrap()
        .get("instructions")
        .and_then(Value::as_str);
    assert_eq!(
        instructions.map(|text| text.lines().next().unwrap_or("")),
        Some(
            r#"CoordinationHub tool groups on: core, locks; off: tasks, messages, spawn, agents, diagnostics, seals. Change them in AGENTS.md with an agent-tools line "coordinationhub: tools <groups>" or "coordinationhub: disable <groups>"."#
        )
    );
    let (text, _) = tool_text(&replies[2]);
    let status = json::parse(&text).unwrap();
    assert_eq!(
        status.get("tool_groups").and_then(Value::as_str),
        Some("core, locks")
    );
    assert_eq!(
        status.get("tools").and_then(Value::as_i64),
        Some((group("core").len() + group("locks").len()) as i64)
    );
}

#[test]
fn an_unknown_name_exits_2_with_one_line() {
    let (out, replies) = session(&[("COORDINATIONHUB_DISABLE", "lokcs")], &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(replies.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(stderr.lines().count(), 1);
    assert!(stderr.starts_with(
        r#"COORDINATIONHUB_DISABLE: unknown group "lokcs"; groups: core, locks, tasks, messages, spawn, agents, diagnostics, seals; tools: register_agent, "#
    ));
    let (out, _) = session(&[("COORDINATIONHUB_TOOLS", "locks,teh_tasks")], &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr)
        .starts_with(r#"COORDINATIONHUB_TOOLS: unknown group "teh_tasks";"#));
    let (out, _) = session(&[("COORDINATIONHUB_DISABLE", "all")], &[]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn core_cannot_be_disabled() {
    // Naming core, or a core tool, in the disable list stops the server.
    let (out, replies) = session(&[("COORDINATIONHUB_DISABLE", "locks, Core")], &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(replies.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim_end(),
        r#"COORDINATIONHUB_DISABLE: group "core" is always on and cannot be disabled"#
    );
    let (out, _) = session(&[("COORDINATIONHUB_DISABLE", "status")], &[]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim_end(),
        r#"COORDINATIONHUB_DISABLE: tool "status" is in group "core", which is always on and cannot be disabled"#
    );
    // An allowlist that leaves core out still exposes it.
    let (_, replies) = session(
        &[("COORDINATIONHUB_TOOLS", "messages")],
        &[("status", json::obj(vec![]))],
    );
    let listed = names(&replies);
    for tool in group("core") {
        assert!(listed.contains(&tool), "{tool} missing");
    }
    assert!(!tool_text(&replies[2]).1);
}

#[test]
fn the_cli_is_unaffected() {
    let base = std::env::temp_dir().join(format!("chub-groups-cli-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&base);
    let out = Command::new(env!("CARGO_BIN_EXE_coordinationhub"))
        .args(["acquire-lock", "a.md", "x", "--json", "--storage-dir"])
        .arg(base.join("store"))
        .arg("--project-root")
        .arg(&base)
        .env("COORDINATIONHUB_DISABLE", "locks")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"acquired\": true"));
}

// ------------------------------------------------------------------
// AGENTS.md `agent-tools` block
// ------------------------------------------------------------------

const BLOCK: &str = "# Project\n\nNotes for agents.\n\n```agent-tools\n# one agent works here; CoordinationHub owns leases\ntrammel: disable locks, notes\ncoordinationhub: tools core, locks tasks   # leases and the board\nchisel: disable locks\n```\n";

#[test]
fn agents_md_block_chooses_the_groups() {
    let (_, replies) = session_with(&[], Some(BLOCK), &[]);
    let mut want = group("core");
    want.extend(group("locks"));
    want.extend(group("tasks"));
    assert_eq!(sorted(names(&replies)), sorted(want));
    let instructions = replies[0]
        .get("result")
        .unwrap()
        .get("instructions")
        .and_then(Value::as_str)
        .unwrap();
    assert!(instructions.starts_with("CoordinationHub tool groups on: core, locks, tasks; off: messages, spawn, agents, diagnostics, seals."));
    assert_eq!(instructions.lines().count(), 2);
    assert_eq!(
        instructions.lines().last(),
        Some(coordinationhub::mcp::WHEN_TO_USE)
    );
}

/// The single-agent setting AGENTS.md and README.md document: with one
/// agent there is nothing to lock or message, and `tools core` leaves only
/// the core tools; the others answer with how to turn them back on.
#[test]
fn the_solo_setting_leaves_only_core() {
    let text = "```agent-tools\ncoordinationhub: tools core\n```\n";
    let (_, replies) = session_with(
        &[],
        Some(text),
        &[(
            "acquire_lock",
            json::obj(vec![
                ("document_path", json::s("a.md")),
                ("agent_id", json::s("x")),
            ]),
        )],
    );
    assert_eq!(sorted(names(&replies)), sorted(group("core")));
    let instructions = replies[0]
        .get("result")
        .unwrap()
        .get("instructions")
        .and_then(Value::as_str)
        .unwrap();
    assert!(
        instructions.starts_with("CoordinationHub tool groups on: core; off: locks, tasks, messages, spawn, agents, diagnostics, seals."),
        "{instructions}"
    );
    let (text, is_error) = tool_text(&replies[2]);
    assert!(is_error);
    assert_eq!(
        text,
        r#"tool "acquire_lock" is disabled (group "locks") by AGENTS.md agent-tools; add "locks" to the "coordinationhub: tools" line to enable"#
    );
}

#[test]
fn a_missing_block_or_an_example_inside_another_fence_changes_nothing() {
    let (_, plain) = session(&[], &[]);
    let nested =
        "Example:\n\n````markdown\n```agent-tools\ncoordinationhub: disable spawn\n```\n````\n";
    for text in ["# Project\n\nNo block here.\n", nested] {
        let (_, replies) = session_with(&[], Some(text), &[]);
        assert_eq!(json::dumps(&replies[0]), json::dumps(&plain[0]));
        assert_eq!(json::dumps(&replies[1]), json::dumps(&plain[1]));
    }
}

#[test]
fn the_environment_wins_per_key() {
    let text =
        "```agent-tools\ncoordinationhub: tools locks, tasks\ncoordinationhub: disable who\n```\n";
    // The env allowlist replaces the file's tools line; the file's disable line still applies.
    let (_, replies) = session_with(&[("COORDINATIONHUB_TOOLS", "locks")], Some(text), &[]);
    let mut want = group("core");
    want.extend(group("locks").into_iter().filter(|tool| tool != "who"));
    assert_eq!(sorted(names(&replies)), sorted(want));
    // The env disable list replaces the file's disable line.
    let (_, replies) = session_with(
        &[("COORDINATIONHUB_DISABLE", "acquire_lock")],
        Some(text),
        &[],
    );
    let listed = names(&replies);
    assert!(listed.contains(&"who".to_string()));
    assert!(!listed.contains(&"acquire_lock".to_string()));
    assert!(listed.contains(&"create_task".to_string()));
    assert!(!listed.contains(&"send_message".to_string()));
}

#[test]
fn file_mistakes_are_warnings_not_failures() {
    let text = "```agent-tools\ncoordinationhub: disable lokcs\ncoordinationhub: disable core\ncoordinationhub: disable spawn\n```\n";
    let (out, replies) = session_with(&[], Some(text), &[("status", json::obj(vec![]))]);
    assert_eq!(out.status.code(), Some(0));
    // The good line applies; the two bad lines are skipped.
    let listed = names(&replies);
    assert_eq!(listed.len(), TOTAL - group("spawn").len());
    let instructions = replies[0]
        .get("result")
        .unwrap()
        .get("instructions")
        .and_then(Value::as_str)
        .unwrap();
    let lines: Vec<&str> = instructions.lines().collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(
        lines[0],
        r#"AGENTS.md agent-tools: unknown group "lokcs" for coordinationhub; groups: core, locks, tasks, messages, spawn, agents, diagnostics, seals"#
    );
    assert_eq!(
        lines[1],
        r#"AGENTS.md agent-tools: group "core" is always on and cannot be disabled for coordinationhub"#
    );
    assert!(lines[2].starts_with("CoordinationHub tool groups on: "));
    let (text, _) = tool_text(&replies[2]);
    let status = json::parse(&text).unwrap();
    assert!(status
        .get("tool_groups_warning")
        .and_then(Value::as_str)
        .unwrap()
        .contains("unknown group \"lokcs\""));
}

#[test]
fn a_tool_hidden_by_the_file_says_how_to_enable_it() {
    let text = "```agent-tools\ncoordinationhub: disable messages\n```\n";
    let (_, replies) = session_with(&[], Some(text), &[("send_message", json::obj(vec![]))]);
    let (text, is_error) = tool_text(&replies[2]);
    assert!(is_error);
    assert_eq!(
        text,
        r#"tool "send_message" is disabled (group "messages") by AGENTS.md agent-tools; remove "messages" from the "coordinationhub: disable" line to enable"#
    );
}

#[test]
fn editing_the_block_mid_session_updates_the_list() {
    use std::io::{BufRead, BufReader};
    let base = scratch();
    let project = base.join("project");
    let mut child = Command::new(env!("CARGO_BIN_EXE_coordinationhub"))
        .arg("serve-mcp")
        .arg("--storage-dir")
        .arg(base.join("store"))
        .arg("--project-root")
        .arg(&project)
        .env_remove("COORDINATIONHUB_TOOLS")
        .env_remove("COORDINATIONHUB_DISABLE")
        .env("COORDINATIONHUB_HOUSEKEEPING", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut send = |line: &str| -> Vec<Value> {
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
        let mut replies = Vec::new();
        loop {
            let mut text = String::new();
            stdout.read_line(&mut text).unwrap();
            let value = json::parse(text.trim_end()).unwrap();
            let done = value.get("id").is_some();
            replies.push(value);
            if done {
                break replies;
            }
        }
    };
    let list = r#"{"jsonrpc":"2.0","id":9,"method":"tools/list"}"#;
    let count = |reply: &Value| {
        reply
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(Value::as_array)
            .map(|t| t.len())
    };
    let init = send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
    let caps = init[0].get("result").unwrap().get("capabilities").unwrap();
    assert_eq!(
        caps.get("tools").and_then(|t| t.get("listChanged")),
        Some(&Value::Bool(true))
    );
    assert_eq!(count(&send(list)[0]), Some(TOTAL));
    // The agent adds a block: the next request is preceded by the notification.
    std::fs::write(
        project.join("AGENTS.md"),
        "```agent-tools\ncoordinationhub: disable spawn\n```\n",
    )
    .unwrap();
    let replies = send(list);
    assert_eq!(replies.len(), 2);
    assert_eq!(
        replies[0].get("method").and_then(Value::as_str),
        Some("notifications/tools/list_changed")
    );
    assert_eq!(count(&replies[1]), Some(TOTAL - group("spawn").len()));
    // An edit that leaves the same tools on sends no notification.
    std::fs::write(
        project.join("AGENTS.md"),
        "```agent-tools\n# still no spawning here\ncoordinationhub: disable spawn\n```\n",
    )
    .unwrap();
    let replies = send(list);
    assert_eq!(replies.len(), 1);
    assert_eq!(count(&replies[0]), Some(TOTAL - group("spawn").len()));
    // Removing the file restores the defaults, with a notification.
    std::fs::remove_file(project.join("AGENTS.md")).unwrap();
    let replies = send(list);
    assert_eq!(replies.len(), 2);
    assert_eq!(count(&replies[1]), Some(TOTAL));
    drop(stdin);
    let _ = child.wait();
}

#[test]
fn this_repos_agents_md_examples_switch_nothing() {
    use coordinationhub::groups::{agent_tools_block, EnvSwitches, Surface};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(root.join("AGENTS.md")).unwrap();
    assert!(text.contains("## Choosing groups"));
    assert!(agent_tools_block(&text).is_none());
    let surface = Surface::resolve(&EnvSwitches::parse(None, None).unwrap(), Some(&text));
    assert!(!surface.configured());
    assert_eq!(surface.exposed(), TOTAL);
    // The server run on this repo lists every tool and adds only the when-to-use line.
    let base = scratch();
    let mut child = Command::new(env!("CARGO_BIN_EXE_coordinationhub"))
        .arg("serve-mcp")
        .arg("--storage-dir")
        .arg(base.join("store"))
        .arg("--project-root")
        .arg(root)
        .env_remove("COORDINATIONHUB_TOOLS")
        .env_remove("COORDINATIONHUB_DISABLE")
        .env("COORDINATIONHUB_HOUSEKEEPING", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n")
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    let replies: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|line| json::parse(line).unwrap())
        .collect();
    assert_eq!(
        replies[0]
            .get("result")
            .unwrap()
            .get("instructions")
            .and_then(Value::as_str),
        Some(coordinationhub::mcp::WHEN_TO_USE)
    );
    assert_eq!(names(&replies).len(), TOTAL);
}
