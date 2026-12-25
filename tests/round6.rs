//! Round 3 field report (1.4.0): a quiet agent is visible, any call is a
//! heartbeat, a hook can send a heartbeat, a hand-back survives a restart,
//! `ready` says what the hub holds, and hints use the harness's tool names.

mod common;

use common::Hub;
use coordinationhub::json::{self, Value};
use coordinationhub::{util, Engine};

fn open(hub: &Hub) -> Engine {
    Engine::open(Some(&hub.store), Some(&hub.project), "hub").unwrap()
}

fn call(engine: &mut Engine, tool: &str, args: Vec<(&str, Value)>) -> Value {
    engine.call(tool, &json::obj(args)).unwrap()
}

/// Makes `agent` look like it made its last call `secs` ago.
fn age(engine: &mut Engine, agent: &str, secs: f64) {
    engine.store.begin().unwrap();
    engine.store.state.agent_mut(agent).unwrap().last_heartbeat = util::now() - secs;
    engine.store.commit().unwrap();
    engine.store.end();
}

fn id(agent: &str) -> (&'static str, Value) {
    ("agent_id", json::s(agent))
}

#[test]
fn status_and_list_agents_lead_with_the_quiet_agents_most_quiet_first() {
    let hub = Hub::new("quiet");
    let mut engine = open(&hub);
    for name in ["busy", "a", "b"] {
        call(&mut engine, "register_agent", vec![id(name)]);
    }
    age(&mut engine, "a", 2520.0);
    age(&mut engine, "b", 5000.0);
    let status = call(&mut engine, "status", vec![]);
    let Value::Object(pairs) = &status else {
        panic!("{status:?}")
    };
    assert_eq!(pairs[0].0, "quiet", "quiet agents come first: {status:?}");
    let quiet = status.get("quiet").and_then(Value::as_array).unwrap();
    assert_eq!(quiet.len(), 2);
    assert_eq!(quiet[0].get("agent_id").and_then(Value::as_str), Some("b"));
    assert_eq!(
        quiet[0].get("quiet_for").and_then(Value::as_str),
        Some("no call for 83 min")
    );
    assert_eq!(quiet[1].get("agent_id").and_then(Value::as_str), Some("a"));
    assert_eq!(
        quiet[1].get("quiet_for").and_then(Value::as_str),
        Some("no call for 42 min")
    );

    let list = call(&mut engine, "list_agents", vec![]);
    let Value::Object(pairs) = &list else {
        panic!()
    };
    assert_eq!(pairs[0].0, "quiet");
    assert_eq!(
        list.get("quiet").and_then(Value::as_array).unwrap().len(),
        2
    );
}

#[test]
fn a_call_that_names_the_agent_counts_as_its_heartbeat() {
    let hub = Hub::new("beat");
    let mut engine = open(&hub);
    call(&mut engine, "register_agent", vec![id("worker")]);
    age(&mut engine, "worker", 3000.0);
    // Not a heartbeat call: a lock request that carries the agent_id.
    call(
        &mut engine,
        "acquire_lock",
        vec![("document_path", json::s("a.txt")), id("worker")],
    );
    let status = call(&mut engine, "status", vec![]);
    assert!(status.get("quiet").is_none(), "{status:?}");
    // A read-only call that names the agent counts too (the store is written).
    age(&mut engine, "worker", 3000.0);
    call(&mut engine, "get_notifications", vec![id("worker")]);
    let status = call(&mut engine, "status", vec![]);
    assert!(status.get("quiet").is_none(), "{status:?}");
    // A call that is only about an agent does not wake it.
    age(&mut engine, "worker", 3000.0);
    call(&mut engine, "get_agent_status", vec![id("worker")]);
    let status = call(&mut engine, "status", vec![]);
    assert_eq!(
        status
            .get("quiet")
            .and_then(Value::as_array)
            .map(|a| a.len()),
        Some(1)
    );
}

#[test]
fn the_heartbeat_command_registers_an_unknown_agent_and_prints_one_line() {
    let hub = Hub::new("hook");
    let first = hub.run(&["heartbeat", "newcomer"]);
    assert_eq!(first.code, 0, "{}", first.stderr);
    assert_eq!(first.stdout.lines().count(), 1, "{}", first.stdout);
    assert!(
        first.stdout.contains("registered newcomer"),
        "{}",
        first.stdout
    );
    let second = hub.run(&["heartbeat", "newcomer"]);
    assert_eq!(second.code, 0, "{}", second.stderr);
    assert_eq!(second.stdout.lines().count(), 1);
    assert!(second.stdout.contains("updated: True"), "{}", second.stdout);
    let list = hub.json(&["list-agents"]);
    assert_eq!(
        list.get("agents")
            .and_then(Value::as_array)
            .map(|a| a.len()),
        Some(1)
    );
}

#[test]
fn a_hand_back_is_written_in_one_call_and_listed_with_its_text_after_a_restart() {
    let hub = Hub::new("handback");
    {
        let mut engine = open(&hub);
        call(&mut engine, "register_agent", vec![id("lead")]);
        call(
            &mut engine,
            "register_agent",
            vec![id("worker"), ("parent_id", json::s("lead"))],
        );
        let made = call(
            &mut engine,
            "hand_back",
            vec![
                id("worker"),
                ("summary", json::s("fixed the parser; tests left")),
                ("files", json::arr(vec![json::s("src/parse.rs")])),
            ],
        );
        assert_eq!(made.get("recorded"), Some(&Value::Bool(true)));
        assert_eq!(
            made.get("to").and_then(Value::as_array).map(|a| a.len()),
            Some(1)
        );
    }
    // A new process: the lead restarted.
    let mut engine = open(&hub);
    let waiting = call(&mut engine, "get_hand_backs", vec![]);
    let items = waiting.get("hand_backs").and_then(Value::as_array).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].get("summary").and_then(Value::as_str),
        Some("fixed the parser; tests left")
    );
    assert_eq!(
        items[0].get("files"),
        Some(&json::arr(vec![json::s("src/parse.rs")]))
    );
    assert_eq!(
        call(&mut engine, "status", vec![]).get("hand_backs_waiting"),
        Some(&Value::Int(1))
    );
    // Any agent (here a new lead) may acknowledge it; then it is no longer waiting.
    let acked = call(
        &mut engine,
        "acknowledge_handoff",
        vec![("handoff_id", json::i(1)), id("lead-2")],
    );
    assert_eq!(acked.get("acknowledged"), Some(&Value::Bool(true)));
    let after = call(&mut engine, "get_hand_backs", vec![]);
    assert_eq!(after.get("count"), Some(&Value::Int(0)));
    let all = call(
        &mut engine,
        "get_hand_backs",
        vec![("include_acknowledged", json::b(true))],
    );
    assert_eq!(all.get("count"), Some(&Value::Int(1)));
    assert!(call(&mut engine, "status", vec![])
        .get("hand_backs_waiting")
        .is_none());
}

#[test]
fn an_empty_hand_back_is_refused_with_what_to_do() {
    let hub = Hub::new("emptyhb");
    let mut engine = open(&hub);
    let err = engine
        .call(
            "hand_back",
            &json::obj(vec![id("w"), ("summary", json::s("  "))]),
        )
        .unwrap_err();
    assert!(err.contains("summary is empty"), "{err}");
}

#[test]
fn ready_is_always_ready_and_counts_what_the_hub_holds() {
    let hub = Hub::new("ready");
    let empty = hub.run(&["ready", "--json"]);
    assert_eq!(empty.code, 0, "{}", empty.stderr);
    let got = json::parse(empty.stdout.trim()).unwrap();
    assert_eq!(got.get("ready"), Some(&Value::Bool(true)));
    assert_eq!(
        got.get("health").and_then(Value::as_str),
        Some("READY_EMPTY")
    );
    assert_eq!(got.get("state").and_then(Value::as_str), Some("missing"));
    assert_eq!(empty.stdout.trim().lines().count(), 1);
    {
        let mut engine = open(&hub);
        for name in ["a", "b", "c"] {
            call(&mut engine, "register_agent", vec![id(name)]);
        }
        age(&mut engine, "b", 2520.0);
        call(
            &mut engine,
            "hand_back",
            vec![id("a"), ("summary", json::s("done"))],
        );
        call(
            &mut engine,
            "hand_back",
            vec![id("c"), ("summary", json::s("done too"))],
        );
    }
    let out = hub.run(&["ready", "--json"]);
    let got = json::parse(out.stdout.trim()).unwrap();
    assert_eq!(got.get("ready"), Some(&Value::Bool(true)));
    assert_eq!(got.get("health").and_then(Value::as_str), Some("READY"));
    assert_eq!(got.get("state").and_then(Value::as_str), Some("ready"));
    assert_eq!(got.get("tool").and_then(Value::as_str), Some("hub"));
    assert_eq!(
        got.get("summary").and_then(Value::as_str),
        Some("3 agents, 1 quiet for 42 min, 0 locks, 2 hand-backs waiting")
    );
    assert_eq!(got.get("fix"), Some(&Value::Null));
    assert!(
        out.stdout.trim().len() < 512,
        "len={}",
        out.stdout.trim().len()
    );
    let text = hub.run(&["ready"]);
    assert_eq!(
        text.stdout.trim(),
        "3 agents, 1 quiet for 42 min, 0 locks, 2 hand-backs waiting"
    );
}

#[test]
fn hints_use_the_harness_prefix_and_never_name_a_disabled_tool() {
    use coordinationhub::groups::Surface;
    use coordinationhub::names;
    // The prefix is added to whole tool names only.
    assert_eq!(
        names::prefixed("call acquire_lock, then release_lock", "hub_"),
        "call hub_acquire_lock, then hub_release_lock"
    );
    // A hint that names a switched-off tool is dropped; the others stay.
    let surface = Surface::parse(None, Some("locks")).unwrap();
    let mut reply = json::obj(vec![
        ("hint", json::s("acquire_lock again to keep editing")),
        ("note", json::s("acquire_lock")),
    ]);
    names::adapt(&mut reply, Some(&surface));
    assert!(reply.get("hint").is_none(), "{reply:?}");
    let on = Surface::all();
    let mut reply = json::obj(vec![("hint", json::s("acquire_lock again"))]);
    names::adapt(&mut reply, Some(&on));
    assert!(reply.get("hint").is_some());
}

/// Walks every hint the server can emit for the lock lapse, quiet and
/// handoff paths against the harness's disabled groups (tasks, spawn,
/// diagnostics): none may name a tool in those groups.
#[test]
fn no_hint_names_a_tool_in_a_harness_disabled_group() {
    use coordinationhub::groups::GROUPS;
    let hub = Hub::new("hintwalk");
    let mut engine = open(&hub);
    call(&mut engine, "register_agent", vec![id("a")]);
    call(&mut engine, "register_agent", vec![id("b")]);
    age(&mut engine, "b", 5000.0);
    let handoff = engine
        .call(
            "complete_handoff",
            &json::obj(vec![("handoff_id", json::i(99))]),
        )
        .map(|v| json::dumps(&v))
        .unwrap_or_default();
    let texts = vec![
        json::dumps(&call(&mut engine, "list_agents", vec![])),
        json::dumps(&call(&mut engine, "status", vec![])),
        json::dumps(&call(&mut engine, "heartbeat", vec![id("a")])),
        handoff,
    ];
    let off: Vec<&str> = GROUPS
        .iter()
        .filter(|(group, _)| matches!(*group, "tasks" | "spawn" | "diagnostics"))
        .flat_map(|(_, tools)| tools.iter().copied().filter(|t| t.contains('_')))
        .collect();
    for text in texts {
        for tool in &off {
            assert!(!text.contains(tool), "{tool} named in {text}");
        }
    }
}

/// Every tool in `tools/list`, with the marked set asserted exactly: a new
/// tool is not read-only until someone lists it here and in
/// `engine::READ_ONLY_TOOLS`.
#[test]
fn exactly_the_pure_readers_carry_read_only_hint() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let hub = Hub::new("annot");
    let mut child = Command::new(env!("CARGO_BIN_EXE_coordinationhub"))
        .args(["serve-mcp", "--storage-dir"])
        .arg(&hub.store)
        .arg("--project-root")
        .arg(&hub.project)
        .env("COORDINATIONHUB_HOUSEKEEPING", "0")
        .env_remove("COORDINATIONHUB_TOOLS")
        .env_remove("COORDINATIONHUB_DISABLE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let reply = json::parse(String::from_utf8_lossy(&out.stdout).lines().next().unwrap()).unwrap();
    let tools = reply
        .get("result")
        .unwrap()
        .get("tools")
        .and_then(Value::as_array)
        .unwrap();
    assert_eq!(tools.len(), 67);
    let mut marked: Vec<String> = Vec::new();
    for tool in tools {
        let name = tool
            .get("name")
            .and_then(Value::as_str)
            .unwrap()
            .to_string();
        if let Some(note) = tool.get("annotations") {
            assert_eq!(note.get("readOnlyHint"), Some(&Value::Bool(true)), "{name}");
            marked.push(name);
        }
    }
    marked.sort();
    let want = [
        "get_agent_relations",
        "get_agent_status",
        "get_agent_tree",
        "get_available_tasks",
        "get_conflicts",
        "get_contention_hotspots",
        "get_file_agent_map",
        "get_hand_backs",
        "get_lock_status",
        "get_pending_spawns",
        "is_subagent_stop_requested",
        "list_agents",
        "list_locks",
        "plan_get",
        "query_tasks",
        "seal_check",
        "seal_ls",
        "status",
        "validate_wave",
    ];
    assert_eq!(marked, want);
}

/// Walks every string literal in the server's source that names a tool in a
/// group the harness switches off (tasks, spawn, diagnostics) and checks the
/// text an agent would receive no longer names it.
#[test]
fn every_message_naming_a_harness_disabled_tool_is_cut() {
    use coordinationhub::groups::{Surface, GROUPS};
    let surface = Surface::parse(None, Some("tasks,spawn,diagnostics")).unwrap();
    let off: Vec<&str> = GROUPS
        .iter()
        .filter(|(g, _)| matches!(*g, "tasks" | "spawn" | "diagnostics"))
        .flat_map(|(_, t)| t.iter().copied().filter(|t| t.contains('_')))
        .collect();
    let mut walked = 0;
    for file in [
        "act_board",
        "act_lock",
        "act_identity",
        "act_view",
        "engine",
        "hooks",
        "waits",
        "house",
    ] {
        let text = std::fs::read_to_string(format!("{}/src/{file}.rs", env!("CARGO_MANIFEST_DIR")))
            .unwrap();
        let body = text.split("#[cfg(test)]").next().unwrap();
        for line in body.lines() {
            for (i, lit) in line.split('"').enumerate() {
                if i % 2 == 0 || !lit.contains(' ') {
                    continue;
                }
                if off.iter().any(|t| lit.contains(t)) {
                    walked += 1;
                    let cut = coordinationhub::names::without_hidden(lit, &surface);
                    let words = cut.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
                    assert!(
                        !words.clone().any(|w| off.contains(&w)),
                        "{file}: still names a hidden tool: {cut}"
                    );
                }
            }
        }
    }
    assert!(walked > 0, "the walk found no message to check");
}
