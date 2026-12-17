//! IDE hook events. One process per event, sharing the hub journal.

use crate::act_identity;
use crate::act_view;
use crate::db::Spawn;
use crate::engine::Engine;
use crate::json::{self, Value};
use crate::util;

const PREFIX: &str = "cc";
const AGY_PREFIX: &str = "agy";

fn is_agy(event: &Value) -> bool {
    event.get("hookEventName").is_some()
        || event.get("conversationId").is_some()
        || event.get("toolCall").is_some()
}

fn vendor(event: &Value) -> &'static str {
    if is_agy(event) {
        AGY_PREFIX
    } else {
        PREFIX
    }
}

/// Fail-open protojson reply for an AGY hook when the hub cannot open.
pub fn fail_open_reply(event: &Value) -> Option<Value> {
    if !is_agy(event) {
        return None;
    }
    let name = event
        .get("hookEventName")
        .or_else(|| event.get("hook_event_name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    match name {
        "PreToolUse" | "Stop" => Some(json::obj(vec![("decision", json::s("allow"))])),
        _ => Some(json::obj(vec![])),
    }
}

fn tool_args(event: &Value) -> Option<&Value> {
    event
        .get("tool_input")
        .or_else(|| event.get("toolCall").and_then(|tc| tc.get("args")))
}

pub fn handle(engine: &mut Engine, event: &Value) -> Option<Value> {
    let agy = is_agy(event);
    let name = event
        .get("hook_event_name")
        .or_else(|| event.get("hookEventName"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let tool = event
        .get("tool_name")
        .and_then(Value::as_str)
        .or_else(|| {
            event
                .get("toolCall")
                .and_then(|tc| tc.get("name"))
                .and_then(Value::as_str)
        })
        .unwrap_or("");
    let session = event
        .get("session_id")
        .or_else(|| event.get("conversationId"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let prefix = vendor(event);
    match name {
        "SessionStart" => {
            ensure_with(
                engine,
                &session_agent_with(prefix, session),
                None,
                None,
                prefix,
            );
            if agy {
                Some(json::obj(vec![]))
            } else {
                None
            }
        }
        "UserPromptSubmit" => {
            let prompt = event
                .get("prompt")
                .or_else(|| event.get("lastUserInput"))
                .and_then(Value::as_str)
                .unwrap_or("");
            on_prompt_with(engine, prefix, session, prompt);
            if agy {
                Some(json::obj(vec![]))
            } else {
                None
            }
        }
        "PreInvocation" => {
            // AGY fires PreInvocation before every model call in a turn (0, 1, 2...).
            // Only update current_task on the first invocation so later tool rounds
            // do not overwrite task updates made mid-turn.
            let first = event
                .get("invocationNum")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                == 0;
            if first {
                let prompt = event
                    .get("lastUserInput")
                    .or_else(|| event.get("prompt"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                on_prompt_with(engine, prefix, session, prompt);
            }
            if agy {
                Some(json::obj(vec![]))
            } else {
                None
            }
        }
        "PostInvocation" if agy => Some(json::obj(vec![])),
        "PreToolUse" if is_write(tool) => on_pre_write(engine, event, session),
        "PreToolUse" if tool == "Agent" => {
            stash(engine, event, session);
            if agy {
                Some(json::obj(vec![("decision", json::s("allow"))]))
            } else {
                None
            }
        }
        "PreToolUse" if agy => Some(json::obj(vec![("decision", json::s("allow"))])),
        "PostToolUse" if is_write(tool) => {
            on_post_write(engine, event, session);
            if agy {
                Some(json::obj(vec![]))
            } else {
                None
            }
        }
        "PostToolUse" if tool == "mcp__stele-context__index" => {
            on_index(engine, event, session);
            if agy {
                Some(json::obj(vec![]))
            } else {
                None
            }
        }
        "PostToolUse" if tool == "mcp__trammel__claim_step" => {
            on_claim(engine, event, session);
            if agy {
                Some(json::obj(vec![]))
            } else {
                None
            }
        }
        "PostToolUse" if agy => Some(json::obj(vec![])),
        "Stop" if agy => Some(json::obj(vec![("decision", json::s("allow"))])),
        "SubagentStart" => {
            on_subagent_start(engine, event, session);
            None
        }
        "SubagentStop" => {
            on_subagent_stop(engine, event, session);
            None
        }
        "SessionEnd" => on_session_end(engine, event, session),
        _ => None,
    }
}

/// The IDE tools that write a file: their PreToolUse takes the file's lock
/// (refused for a locked file or a superseded plan area) and their
/// PostToolUse notifies and releases.
fn is_write(tool: &str) -> bool {
    matches!(
        tool,
        "Write"
            | "Edit"
            | "MultiEdit"
            | "NotebookEdit"
            | "write_file"
            | "edit_file"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
    )
}

/// The file a write event names: `file_path` or `notebook_path` (Claude Code),
/// or `toolCall.args.{Path,TargetFile,path,file_path}` (AGY).
fn written_path(event: &Value) -> Option<&str> {
    if let Some(input) = event.get("tool_input") {
        if let Some(p) = input
            .get("file_path")
            .and_then(Value::as_str)
            .or_else(|| input.get("notebook_path").and_then(Value::as_str))
        {
            return Some(p);
        }
    }
    let args = event.get("toolCall").and_then(|tc| tc.get("args"))?;
    for key in ["Path", "TargetFile", "path", "file_path", "target_file"] {
        if let Some(p) = args
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(p);
        }
    }
    None
}

fn session_agent_with(prefix: &str, session_id: &str) -> String {
    format!("hub.{prefix}.{}", sanitize(session_id))
}

fn session_agent(session_id: &str) -> String {
    session_agent_with(PREFIX, session_id)
}

fn sanitize(session_id: &str) -> String {
    if session_id.is_empty() {
        return "unknown".into();
    }
    if session_id
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return session_id.chars().take(12).collect();
    }
    sha256_hex(session_id).chars().take(12).collect()
}

fn raw_id(event: &Value) -> Option<&str> {
    event
        .get("agent_id")
        .and_then(Value::as_str)
        .or_else(|| event.get("subagent_id").and_then(Value::as_str))
}

fn subagent_type(event: &Value) -> String {
    let kind = event
        .get("agent_type")
        .and_then(Value::as_str)
        .or_else(|| {
            event
                .get("tool_input")
                .and_then(|v| v.get("subagent_type"))
                .and_then(Value::as_str)
        })
        .unwrap_or("agent");
    // The type becomes part of an agent ID: one printable line, kept short.
    let kind: String = kind
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
                '_'
            } else {
                ch
            }
        })
        .take(64)
        .collect();
    if kind.is_empty() {
        "agent".into()
    } else {
        kind
    }
}

/// The hub agent registered for this IDE's raw subagent ID, if any.
fn mapped(engine: &Engine, raw: &str) -> Option<String> {
    engine
        .store
        .state
        .agents
        .iter()
        .find(|agent| {
            agent.raw_ide_id.as_deref() == Some(raw) && agent.ide_vendor.as_deref() == Some(PREFIX)
        })
        .map(|agent| agent.agent_id.clone())
}

/// The first `{parent}.{kind}.{n}` no agent has used, as 0.8.0's
/// `subagent_id` counted them.
fn next_child_id(engine: &Engine, parent: &str, kind: &str) -> String {
    (0..)
        .map(|n| format!("{parent}.{kind}.{n}"))
        .find(|id| engine.store.state.agent(id).is_none())
        .unwrap_or_else(|| format!("{parent}.{kind}.0"))
}

/// The child agent for a subagent's raw IDE ID: the one already tied to
/// it, or a new `{parent}.{kind}.{n}` registered under the session agent
/// in the same journal transaction, so two subagents starting at once get
/// two IDs. Returns the ID and whether it was registered just now.
fn child_for_raw(
    engine: &mut Engine,
    session: &str,
    raw: &str,
    kind: &str,
) -> Result<(String, bool), String> {
    let _ = engine.store.begin();
    let known = mapped(engine, raw);
    engine.store.end();
    if let Some(found) = known {
        return Ok((found, false));
    }
    let parent = session_agent(session);
    ensure(engine, &parent, None, None);
    let _ = engine.store.begin();
    // Looked up again under the journal lock: another hook process may
    // have registered this subagent meanwhile.
    if let Some(found) = mapped(engine, raw) {
        engine.store.end();
        return Ok((found, false));
    }
    let child = next_child_id(engine, &parent, kind);
    let root = engine.project_root.clone();
    let worktree = root
        .as_ref()
        .map(|path| util::path_str(path))
        .unwrap_or_default();
    let url = std::env::var("COORDINATIONHUB_COORDINATION_URL")
        .unwrap_or_else(|_| "http://localhost:9877".into());
    if let Err(err) = act_identity::check_parent_lineage(&engine.store.state, &child, Some(&parent))
    {
        engine.store.end();
        return Err(err);
    }
    let _ = act_identity::register(
        &mut engine.store.state,
        &child,
        Some(&parent),
        &worktree,
        Some(raw),
        Some(PREFIX),
        engine.graph.is_some(),
        &url,
    );
    let _ = engine.store.commit();
    engine.store.end();
    Ok((child, true))
}

fn ensure(engine: &mut Engine, agent_id: &str, parent: Option<&str>, raw: Option<&str>) {
    ensure_with(engine, agent_id, parent, raw, PREFIX);
}

fn ensure_with(
    engine: &mut Engine,
    agent_id: &str,
    parent: Option<&str>,
    raw: Option<&str>,
    prefix: &str,
) {
    let _ = engine.store.begin();
    let existing = engine
        .store
        .state
        .agent(agent_id)
        .map(|agent| (agent.status == "active", agent.parent_id.clone()));
    if let Some((true, _)) = existing {
        let _ = act_identity::heartbeat(&mut engine.store.state, agent_id);
        let _ = engine.store.commit();
        engine.store.end();
        return;
    }
    // Registering a known agent again keeps its parent unless one is given.
    let kept = existing.and_then(|(_, parent)| parent);
    let parent = parent.or(kept.as_deref());
    let root = engine.project_root.clone();
    let worktree = root
        .as_ref()
        .map(|path| util::path_str(path))
        .unwrap_or_default();
    let url = std::env::var("COORDINATIONHUB_COORDINATION_URL")
        .unwrap_or_else(|_| "http://localhost:9877".into());
    let _ = act_identity::check_parent_lineage(&engine.store.state, agent_id, parent).map(|()| {
        act_identity::register(
            &mut engine.store.state,
            agent_id,
            parent,
            &worktree,
            raw,
            Some(prefix),
            engine.graph.is_some(),
            &url,
        )
    });
    let _ = engine.store.commit();
    engine.store.end();
}

/// The hub agent an event acts as: the session agent, or for a subagent's
/// event (it carries the subagent's raw ID) that subagent's child agent,
/// registered now if its SubagentStart was missed. A raw ID is never used
/// as an agent ID, so a subagent never shows up as a root agent.
fn resolve(engine: &mut Engine, event: &Value, session: &str) -> Result<String, String> {
    match raw_id(event) {
        Some(raw) => child_for_raw(engine, session, raw, &subagent_type(event)).map(|(id, _)| id),
        None => Ok(session_agent_with(vendor(event), session)),
    }
}

fn on_prompt_with(engine: &mut Engine, prefix: &str, session: &str, prompt: &str) {
    let prompt = redact(prompt.trim());
    if prompt.is_empty() {
        return;
    }
    let summary = if prompt.chars().count() <= 120 {
        prompt
    } else {
        let cut: String = prompt.chars().take(117).collect();
        format!("{cut}...")
    };
    let summary = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    let agent = session_agent_with(prefix, session);
    ensure_with(engine, &agent, None, None, prefix);
    let _ = engine.call(
        "update_agent_status",
        &json::obj(vec![
            ("agent_id", json::s(&agent)),
            ("current_task", json::s(summary)),
        ]),
    );
}

fn on_pre_write(engine: &mut Engine, event: &Value, session: &str) -> Option<Value> {
    let agy = is_agy(event);
    let prefix = vendor(event);
    let Some(path) = written_path(event) else {
        return if agy {
            Some(json::obj(vec![("decision", json::s("allow"))]))
        } else {
            None
        };
    };
    let agent = match resolve(engine, event, session) {
        Ok(agent) => agent,
        Err(err) => {
            let reason = format!("[CoordinationHub] {path} was not locked: {err}");
            if agy {
                return Some(json::obj(vec![
                    ("decision", json::s("deny")),
                    ("reason", json::s(reason)),
                ]));
            }
            return Some(json::obj(vec![(
                "hookSpecificOutput",
                json::obj(vec![
                    ("hookEventName", json::s("PreToolUse")),
                    ("permissionDecision", json::s("deny")),
                    ("permissionDecisionReason", json::s(reason)),
                ]),
            )]));
        }
    };
    ensure_with(engine, &agent, None, raw_id(event), prefix);
    let _ = engine.call(
        "admin_locks",
        &json::obj(vec![
            ("action", json::s("reap_expired")),
            ("grace_seconds", json::f(120.0)),
        ]),
    );
    let result = engine
        .call(
            "acquire_lock",
            &json::obj(vec![
                ("document_path", json::s(path)),
                ("agent_id", json::s(&agent)),
                ("ttl", json::f(300.0)),
            ]),
        )
        .unwrap_or(json::obj(vec![("acquired", json::b(false))]));
    if result.get("acquired").and_then(Value::as_bool) == Some(true) {
        if agy {
            return Some(json::obj(vec![("decision", json::s("allow"))]));
        }
        return Some(json::obj(vec![(
            "hookSpecificOutput",
            json::obj(vec![
                ("hookEventName", json::s("PreToolUse")),
                ("permissionDecision", json::s("allow")),
                (
                    "additionalContext",
                    json::s(format!("[CoordinationHub] Lock acquired: {path}")),
                ),
            ]),
        )]));
    }
    let holder = result
        .get("locked_by")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    if holder == agent {
        return if agy {
            Some(json::obj(vec![("decision", json::s("allow"))]))
        } else {
            None
        };
    }
    let reason = denied_reason(path, &result);
    if agy {
        return Some(json::obj(vec![
            ("decision", json::s("deny")),
            ("reason", json::s(reason)),
        ]));
    }
    Some(json::obj(vec![(
        "hookSpecificOutput",
        json::obj(vec![
            ("hookEventName", json::s("PreToolUse")),
            ("permissionDecision", json::s("deny")),
            ("permissionDecisionReason", json::s(reason)),
        ]),
    )]))
}

/// Why a write was refused, and what the blocked agent can do. It never
/// suggests releasing or stealing the holder's lock: `release-lock` trusts
/// the agent ID it is given, so that would break another agent's work.
fn denied_reason(path: &str, result: &Value) -> String {
    let next = "Do not edit it now. Message the holder (send_message), wait for the lock (wait_for_locks, or acquire_lock with retry=true), or work on another file meanwhile.";
    if result.get("superseded").is_some() {
        let why = result
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("paused: do not resume");
        return format!(
            "[CoordinationHub] {path}: {why}. The plan marks this area superseded; plan_get shows the plan. Work on what replaced it instead, or ask the lead agent."
        );
    }
    if let Some(scope) = result.get("scope_violation") {
        let why = scope
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("the file is outside your declared scope");
        return format!(
            "[CoordinationHub] {path} was not locked: {why}. Widen your scope with update_agent_status, or work inside it."
        );
    }
    let holder = result
        .get("locked_by")
        .and_then(Value::as_str)
        .unwrap_or("another agent");
    let until = match result.get("expires_at").and_then(Value::as_f64) {
        Some(at) => {
            let left = (at - util::now()).max(0.0).round() as i64;
            format!(
                " until {} (about {left} s from now, unless renewed)",
                util::local_stamp(at)
            )
        }
        None => String::new(),
    };
    format!("[CoordinationHub] {path} is locked by {holder}{until}. {next}")
}

fn on_post_write(engine: &mut Engine, event: &Value, session: &str) {
    let Some(path) = written_path(event) else {
        return;
    };
    let Ok(agent) = resolve(engine, event, session) else {
        return;
    };
    let _ = engine.call(
        "notify_change",
        &json::obj(vec![
            ("document_path", json::s(path)),
            ("change_type", json::s("modified")),
            ("agent_id", json::s(&agent)),
        ]),
    );
    let _ = engine.store.begin();
    let root = engine.project_root.clone();
    act_view::claim_ownership(&mut engine.store.state, path, &agent, root.as_deref());
    let _ = engine.store.commit();
    engine.store.end();
    let _ = engine.call(
        "release_lock",
        &json::obj(vec![
            ("document_path", json::s(path)),
            ("agent_id", json::s(agent)),
        ]),
    );
}

fn stash(engine: &mut Engine, event: &Value, session: &str) {
    let tool_use = event
        .get("tool_use_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let input = event.get("tool_input");
    let kind = input
        .and_then(|v| v.get("subagent_type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if tool_use.is_empty() || kind.is_empty() {
        return;
    }
    let description = input
        .and_then(|v| v.get("description"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let prompt = input
        .and_then(|v| v.get("prompt"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let _ = engine.store.begin();
    engine.store.state.spawns.push(Spawn {
        id: format!("hook:{tool_use}"),
        parent_agent_id: session.to_string(),
        subagent_type: Some(kind.into()),
        // Redacted like a user prompt: these rows sit in the shared journal.
        description: Some(redact(description)),
        prompt: Some(redact(prompt)),
        created_at: util::now(),
        consumed_at: None,
        status: "pending".into(),
        source: "hook_stash".into(),
        child_agent_id: None,
        stop_requested: false,
    });
    let _ = engine.store.commit();
    engine.store.end();
}

fn consume_stash(engine: &mut Engine, session: &str, kind: &str) -> Option<String> {
    let _ = engine.store.begin();
    let found = engine
        .store
        .state
        .spawns
        .iter_mut()
        .find(|row| {
            row.source == "hook_stash"
                && row.status == "pending"
                && row.parent_agent_id == session
                && row.subagent_type.as_deref() == Some(kind)
        })
        .map(|row| {
            row.status = "consumed".into();
            row.consumed_at = Some(util::now());
            row.description.clone().unwrap_or_default()
        });
    let _ = engine.store.commit();
    engine.store.end();
    found
}

fn on_subagent_start(engine: &mut Engine, event: &Value, session: &str) {
    let parent = session_agent(session);
    ensure(engine, &parent, None, None);
    let kind = subagent_type(event);
    let pending = consume_stash(engine, session, &kind);
    let description = pending.or_else(|| {
        event
            .get("tool_input")
            .and_then(|v| v.get("description"))
            .and_then(Value::as_str)
            .map(redact)
    });
    let child = match raw_id(event) {
        Some(raw) => {
            let Ok((child, fresh)) = child_for_raw(engine, session, raw, &kind) else {
                return;
            };
            if !fresh {
                // Seen before (a background agent fires SubagentStart twice).
                let _ = engine.call("heartbeat", &json::obj(vec![("agent_id", json::s(&child))]));
            }
            child
        }
        None => {
            let child = format!("{parent}.{kind}.0");
            ensure(engine, &child, Some(&parent), None);
            child
        }
    };
    if let Some(task) = description {
        if !task.is_empty() {
            let _ = engine.call(
                "update_agent_status",
                &json::obj(vec![
                    ("agent_id", json::s(&child)),
                    ("current_task", json::s(task)),
                ]),
            );
        }
    }
    let _ = engine.call(
        "report_subagent_spawned",
        &json::obj(vec![
            ("parent_agent_id", json::s(&parent)),
            ("child_agent_id", json::s(child)),
            ("subagent_type", json::s(kind)),
            ("source", json::s(PREFIX)),
            ("caller_agent_id", json::s(&parent)),
        ]),
    );
}

/// Deregisters the child of the subagent that stopped: the one tied to its
/// raw ID, so a sibling of the same type keeps running. An unknown raw ID
/// stops nothing.
fn on_subagent_stop(engine: &mut Engine, event: &Value, session: &str) {
    let parent = session_agent(session);
    let child = match raw_id(event) {
        Some(raw) => {
            let _ = engine.store.begin();
            let found = mapped(engine, raw);
            engine.store.end();
            match found {
                Some(child) => child,
                None => return,
            }
        }
        None => format!("{parent}.{}.0", subagent_type(event)),
    };
    let _ = engine.call(
        "deregister_agent",
        &json::obj(vec![("agent_id", json::s(child))]),
    );
}

fn on_index(engine: &mut Engine, event: &Value, session: &str) {
    let Ok(agent) = resolve(engine, event, session) else {
        return;
    };
    let input = tool_args(event);
    let mut paths = Vec::new();
    if let Some(path) = input
        .and_then(|v| v.get("document_path"))
        .and_then(Value::as_str)
        .or_else(|| input.and_then(|v| v.get("path")).and_then(Value::as_str))
    {
        paths.push(path.to_string());
    }
    if let Some(items) = input.and_then(|v| v.get("paths")).and_then(Value::as_array) {
        for item in items {
            if let Some(path) = item.as_str() {
                paths.push(path.to_string());
            }
        }
    }
    for path in paths {
        let _ = engine.call(
            "notify_change",
            &json::obj(vec![
                ("document_path", json::s(path)),
                ("change_type", json::s("indexed")),
                ("agent_id", json::s(&agent)),
            ]),
        );
    }
}

fn on_claim(engine: &mut Engine, event: &Value, session: &str) {
    let Ok(agent) = resolve(engine, event, session) else {
        return;
    };
    ensure_with(engine, &agent, None, raw_id(event), vendor(event));
    let input = tool_args(event);
    let step = input
        .and_then(|v| v.get("step_id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let plan = input
        .and_then(|v| v.get("plan_id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let task = if plan.is_empty() {
        step.to_string()
    } else {
        format!("trammel:{plan}/{step}")
    };
    let _ = engine.call(
        "update_agent_status",
        &json::obj(vec![
            ("agent_id", json::s(agent)),
            ("current_task", json::s(task)),
        ]),
    );
}

fn on_session_end(engine: &mut Engine, event: &Value, session: &str) -> Option<Value> {
    let agy = is_agy(event);
    let agent = session_agent_with(vendor(event), session);
    let status = engine
        .call("status", &json::obj(vec![]))
        .unwrap_or(json::obj(vec![]));
    let summary = format!(
        "{} agents tracked, {} locks held, {} conflicts, {} notifications",
        status
            .get("registered_agents")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        status
            .get("active_locks")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        status
            .get("recent_conflicts")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        status
            .get("pending_notifications")
            .and_then(Value::as_i64)
            .unwrap_or(0)
    );
    let _ = engine.call(
        "admin_locks",
        &json::obj(vec![
            ("action", json::s("release_by_agent")),
            ("agent_id", json::s(&agent)),
        ]),
    );
    let _ = engine.call(
        "deregister_agent",
        &json::obj(vec![("agent_id", json::s(agent))]),
    );
    if agy {
        return Some(json::obj(vec![]));
    }
    Some(json::obj(vec![(
        "hookSpecificOutput",
        json::obj(vec![
            ("hookEventName", json::s("SessionEnd")),
            (
                "additionalContext",
                json::s(format!("[CoordinationHub] Session summary: {summary}")),
            ),
        ]),
    )]))
}

fn redact(text: &str) -> String {
    let mut out = text.to_string();
    out = replace_pattern(&out, Pattern::ApiKey);
    out = replace_pattern(&out, Pattern::Bearer);
    out = replace_pattern(&out, Pattern::Ghp);
    out = replace_pattern(&out, Pattern::GithubPat);
    out = replace_pattern(&out, Pattern::Akia);
    out = replace_pattern(&out, Pattern::Email);
    out = replace_pattern(&out, Pattern::Hex);
    out
}

enum Pattern {
    ApiKey,
    Bearer,
    Ghp,
    GithubPat,
    Akia,
    Email,
    Hex,
}

fn replace_pattern(text: &str, pattern: Pattern) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        if let Some((end, replacement)) = match_at(&chars, index, &pattern) {
            out.push_str(replacement);
            index = end;
        } else {
            out.push(chars[index]);
            index += 1;
        }
    }
    out
}

fn word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn edge(chars: &[char], start: usize, end: usize) -> bool {
    let left = start == 0 || !word(chars[start - 1]);
    let right = end >= chars.len() || !word(chars[end]);
    let starts_word = start < chars.len() && word(chars[start]);
    let ends_word = end > start && word(chars[end - 1]);
    (start == 0 || left) && starts_word && ends_word && (end >= chars.len() || right)
}

fn match_at(chars: &[char], index: usize, pattern: &Pattern) -> Option<(usize, &'static str)> {
    if !edge_start(chars, index) {
        return None;
    }
    match pattern {
        Pattern::ApiKey => class_token(chars, index, "sk-", 16, true, "[REDACTED_API_KEY]"),
        Pattern::Bearer => bearer_token(chars, index),
        Pattern::Ghp => class_token(chars, index, "ghp_", 20, false, "[REDACTED_GH_PAT]"),
        Pattern::GithubPat => {
            class_token(chars, index, "github_pat_", 20, false, "[REDACTED_GH_PAT]")
        }
        Pattern::Akia => akia_token(chars, index),
        Pattern::Email => email_token(chars, index),
        Pattern::Hex => hex_token(chars, index),
    }
}

fn edge_start(chars: &[char], index: usize) -> bool {
    index == 0 || !word(chars[index - 1])
}

fn class_token(
    chars: &[char],
    index: usize,
    prefix: &str,
    min_tail: usize,
    dashes: bool,
    replacement: &'static str,
) -> Option<(usize, &'static str)> {
    let prefix: Vec<char> = prefix.chars().collect();
    if chars.len() < index + prefix.len() || chars[index..index + prefix.len()] != prefix[..] {
        return None;
    }
    let mut end = index + prefix.len();
    while end < chars.len() && class_char(chars[end], dashes) {
        end += 1;
    }
    while end > index + prefix.len() && !word(chars[end - 1]) {
        end -= 1;
    }
    if end - (index + prefix.len()) < min_tail || !edge(chars, index, end) {
        return None;
    }
    Some((end, replacement))
}

fn class_char(ch: char, dashes: bool) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || (dashes && ch == '-')
}

fn bearer_token(chars: &[char], index: usize) -> Option<(usize, &'static str)> {
    let word_b: Vec<char> = chars[index..].iter().take(6).copied().collect();
    if word_b.len() < 6
        || !word_b
            .iter()
            .collect::<String>()
            .eq_ignore_ascii_case("bearer")
    {
        return None;
    }
    let mut end = index + 6;
    if end >= chars.len() || !chars[end].is_whitespace() {
        return None;
    }
    while end < chars.len() && chars[end].is_whitespace() {
        end += 1;
    }
    let token = end;
    while end < chars.len()
        && (chars[end].is_ascii_alphanumeric() || matches!(chars[end], '.' | '_' | '-'))
    {
        end += 1;
    }
    while end > token && !word(chars[end - 1]) {
        end -= 1;
    }
    if end == token || !edge(chars, index, end) {
        return None;
    }
    Some((end, "Bearer [REDACTED]"))
}

fn akia_token(chars: &[char], index: usize) -> Option<(usize, &'static str)> {
    if chars.len() < index + 20 {
        return None;
    }
    if chars[index..index + 4].iter().collect::<String>() != "AKIA" {
        return None;
    }
    if !chars[index + 4..index + 20]
        .iter()
        .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit())
    {
        return None;
    }
    if !edge(chars, index, index + 20) {
        return None;
    }
    Some((index + 20, "[REDACTED_AWS_KEY_ID]"))
}

fn email_token(chars: &[char], index: usize) -> Option<(usize, &'static str)> {
    let mut end = index;
    if !chars
        .get(end)
        .map(|ch| ch.is_ascii_alphanumeric())
        .unwrap_or(false)
    {
        return None;
    }
    while end < chars.len()
        && (chars[end].is_ascii_alphanumeric() || matches!(chars[end], '.' | '_' | '%' | '+' | '-'))
    {
        end += 1;
    }
    if end >= chars.len() || chars[end] != '@' {
        return None;
    }
    let at = end;
    end += 1;
    let domain = end;
    let mut dots = 0;
    while end < chars.len()
        && (chars[end].is_ascii_alphanumeric() || chars[end] == '.' || chars[end] == '-')
    {
        if chars[end] == '.' {
            dots += 1;
        }
        end += 1;
    }
    if dots < 1 || end == domain {
        return None;
    }
    let tld_start = chars[..end]
        .iter()
        .rposition(|ch| *ch == '.')
        .unwrap_or(end);
    let tld: String = chars[tld_start + 1..end].iter().collect();
    if tld.len() < 2 || !tld.chars().all(|ch| ch.is_ascii_alphabetic()) {
        return None;
    }
    if at == index || !edge(chars, index, end) {
        return None;
    }
    Some((end, "[REDACTED_EMAIL]"))
}

fn hex_token(chars: &[char], index: usize) -> Option<(usize, &'static str)> {
    let mut end = index;
    // Any case: an upper- or mixed-case hex secret is as secret.
    while end < chars.len() && chars[end].is_ascii_hexdigit() {
        end += 1;
    }
    if end - index < 32 || !edge(chars, index, end) {
        return None;
    }
    Some((end, "[REDACTED_HEX]"))
}

/// SHA-256 of `text` as lowercase hex, from the embedded Velum core.
fn sha256_hex(text: &str) -> String {
    crate::velum::crypto::sha256_hex(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_engine(tag: &str) -> (std::path::PathBuf, Engine) {
        let dir = std::env::temp_dir().join(format!("chub-agy-hooks-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = dir.join("store");
        let engine = Engine::open(Some(&store), Some(&dir), "default").unwrap();
        (dir, engine)
    }

    #[test]
    fn agy_lifecycle_hooks_use_agy_prefix_and_protojson() {
        let (dir, mut engine) = temp_engine("lifecycle");

        // SessionStart registers hub.agy.<id> with ide_vendor = "agy" and emits {}.
        let start = json::obj(vec![
            ("hookEventName", json::s("SessionStart")),
            ("conversationId", json::s("conv-alpha-123")),
            ("cwd", json::s(dir.to_string_lossy())),
        ]);
        let reply = handle(&mut engine, &start).unwrap();
        assert_eq!(json::dumps(&reply), "{}");
        let agent = engine.store.state.agent("hub.agy.conv-alpha-1").unwrap();
        assert_eq!(agent.ide_vendor.as_deref(), Some("agy"));

        // PreInvocation invocationNum=0 updates current_task; invocationNum=1 does not overwrite it.
        let pre0 = json::obj(vec![
            ("hookEventName", json::s("PreInvocation")),
            ("conversationId", json::s("conv-alpha-123")),
            ("invocationNum", Value::Int(0)),
            ("lastUserInput", json::s("Fix macOS build")),
        ]);
        assert_eq!(json::dumps(&handle(&mut engine, &pre0).unwrap()), "{}");
        let task_of = |engine: &mut Engine, id: &str| -> Option<String> {
            engine
                .call(
                    "get_agent_status",
                    &json::obj(vec![("agent_id", json::s(id))]),
                )
                .ok()
                .and_then(|v| {
                    v.get("current_task")
                        .and_then(Value::as_str)
                        .map(String::from)
                })
        };
        assert_eq!(
            task_of(&mut engine, "hub.agy.conv-alpha-1").as_deref(),
            Some("Fix macOS build")
        );

        let _ = engine.call(
            "update_agent_status",
            &json::obj(vec![
                ("agent_id", json::s("hub.agy.conv-alpha-1")),
                ("current_task", json::s("trammel:plan/step-2")),
            ]),
        );
        let pre1 = json::obj(vec![
            ("hookEventName", json::s("PreInvocation")),
            ("conversationId", json::s("conv-alpha-123")),
            ("invocationNum", Value::Int(1)),
            ("lastUserInput", json::s("Fix macOS build")),
        ]);
        assert_eq!(json::dumps(&handle(&mut engine, &pre1).unwrap()), "{}");
        assert_eq!(
            task_of(&mut engine, "hub.agy.conv-alpha-1").as_deref(),
            Some("trammel:plan/step-2")
        );

        // PreToolUse edit_file acquires lock and allows; second AGY session is denied with protojson.
        let target = dir.join("src/lib.rs");
        let pre_write_1 = json::obj(vec![
            ("hookEventName", json::s("PreToolUse")),
            ("conversationId", json::s("conv-alpha-123")),
            (
                "toolCall",
                json::obj(vec![
                    ("name", json::s("edit_file")),
                    (
                        "args",
                        json::obj(vec![("Path", json::s(target.to_string_lossy()))]),
                    ),
                ]),
            ),
        ]);
        let r1 = handle(&mut engine, &pre_write_1).unwrap();
        assert_eq!(r1.get("decision").and_then(Value::as_str), Some("allow"));

        let pre_write_2 = json::obj(vec![
            ("hookEventName", json::s("PreToolUse")),
            ("conversationId", json::s("conv-beta-456")),
            (
                "toolCall",
                json::obj(vec![
                    ("name", json::s("write_file")),
                    (
                        "args",
                        json::obj(vec![("Path", json::s(target.to_string_lossy()))]),
                    ),
                ]),
            ),
        ]);
        let r2 = handle(&mut engine, &pre_write_2).unwrap();
        assert_eq!(r2.get("decision").and_then(Value::as_str), Some("deny"));
        assert!(r2
            .get("reason")
            .and_then(Value::as_str)
            .is_some_and(|s| s.contains("hub.agy.conv-alpha-1")));

        // PostToolUse releases the lock and returns {}.
        let post_write = json::obj(vec![
            ("hookEventName", json::s("PostToolUse")),
            ("conversationId", json::s("conv-alpha-123")),
            (
                "toolCall",
                json::obj(vec![
                    ("name", json::s("edit_file")),
                    (
                        "args",
                        json::obj(vec![("Path", json::s(target.to_string_lossy()))]),
                    ),
                ]),
            ),
        ]);
        assert_eq!(
            json::dumps(&handle(&mut engine, &post_write).unwrap()),
            "{}"
        );

        // Second session can now acquire the lock.
        let r2_after = handle(&mut engine, &pre_write_2).unwrap();
        assert_eq!(
            r2_after.get("decision").and_then(Value::as_str),
            Some("allow")
        );

        // Stop and PostInvocation emit valid AGY protojson.
        let stop = json::obj(vec![
            ("hookEventName", json::s("Stop")),
            ("conversationId", json::s("conv-alpha-123")),
        ]);
        assert_eq!(
            handle(&mut engine, &stop)
                .unwrap()
                .get("decision")
                .and_then(Value::as_str),
            Some("allow")
        );
        let post_inv = json::obj(vec![
            ("hookEventName", json::s("PostInvocation")),
            ("conversationId", json::s("conv-alpha-123")),
        ]);
        assert_eq!(json::dumps(&handle(&mut engine, &post_inv).unwrap()), "{}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
