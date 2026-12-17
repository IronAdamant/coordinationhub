//! Round 6 (post-1.7.0) fixes:
//! 1. `ready --json` reports `tools` (`exposed`, `groups_on`, `groups_off`,
//!    `tools_off`) and `commands` so callers never guess from a version number.
//! 2. `validate_wave`: unscoped agents overlap every other agent, zero agents
//!    or missing store return `valid: false` with `why_empty`, input size is
//!    capped, and the check does not hold the store lock while comparing globs.
//! 3. Lock keys fold case on Windows/macOS for files not yet created; on
//!    Windows trailing dots and `\\?\` forms meet the same lock.
//! 4. Caps that hold: pruning notifications does not reset `seam_defect`'s
//!    reopen cap, a signal with no root errors without spending the reopen,
//!    and re-registering without `parent_id` does not reset depth.
//! 5. Gate scope refusal names the declared scope and what to do next.

mod common;

use common::Hub;
use coordinationhub::act_lock::{MAX_WAVE_AGENTS, MAX_WAVE_GLOBS};
use coordinationhub::json::{self, Value};
use coordinationhub::Engine;
use std::process::Command;

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    json::obj(pairs)
}

fn open(hub: &Hub) -> Engine {
    Engine::open(Some(&hub.store), Some(&hub.project), "hub").unwrap()
}

fn call(engine: &mut Engine, tool: &str, args: Value) -> Value {
    engine.call(tool, &args).unwrap()
}

fn ready_json_with_env(hub: &Hub, env: &[(&str, &str)]) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_coordinationhub"));
    cmd.args(["ready", "--json", "--storage-dir"])
        .arg(&hub.store)
        .arg("--project-root")
        .arg(&hub.project)
        .current_dir(&hub.project)
        .env_remove("COORDINATIONHUB_TOOLS")
        .env_remove("COORDINATIONHUB_DISABLE")
        .env_remove("COORDINATIONHUB_PROJECT_ROOT")
        .env("COORDINATIONHUB_HOUSEKEEPING", "0");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    json::parse(&String::from_utf8_lossy(&out.stdout)).unwrap()
}

// ---------------------------------------------------------------------------
// 1. ready --json reports tools and commands
// ---------------------------------------------------------------------------

#[test]
fn ready_json_reports_tools_surface_and_commands() {
    let hub = Hub::new("ready-tools");
    std::fs::write(
        hub.project.join("AGENTS.md"),
        "# Project\n\n```agent-tools\ncoordinationhub: tools core, locks, tasks, messages, agents\n```\n",
    )
    .unwrap();

    // Matches the lean profile + allow-list from the field report.
    let got = ready_json_with_env(
        &hub,
        &[(
            "COORDINATIONHUB_DISABLE",
            "agents,refresh_lock,get_lock_status",
        )],
    );
    let tools = got.get("tools").expect("ready --json must include tools");
    let groups_on: Vec<&str> = tools
        .get("groups_on")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(groups_on, vec!["core", "locks", "tasks", "messages"]);

    let groups_off = tools.get("groups_off").and_then(Value::as_array).unwrap();
    let seals = groups_off
        .iter()
        .find(|row| row.get("group").and_then(Value::as_str) == Some("seals"))
        .expect("seals must be in groups_off");
    let enable = seals.get("enable").and_then(Value::as_str).unwrap();
    assert!(
        enable.contains("seals") && enable.contains("AGENTS.md"),
        "unexpected seals enable hint: {enable}"
    );
    let agents_off = groups_off
        .iter()
        .find(|row| row.get("group").and_then(Value::as_str) == Some("agents"))
        .expect("agents must be in groups_off");
    assert!(agents_off
        .get("enable")
        .and_then(Value::as_str)
        .unwrap()
        .contains("COORDINATIONHUB_DISABLE"));

    let tools_off = tools.get("tools_off").and_then(Value::as_array).unwrap();
    let off_names: Vec<&str> = tools_off
        .iter()
        .filter_map(|row| row.get("tool").and_then(Value::as_str))
        .collect();
    assert_eq!(off_names, vec!["refresh_lock", "get_lock_status"]);

    let exposed = tools.get("exposed").and_then(Value::as_i64).unwrap();
    // core(5) + locks(14 - 2) + tasks(9) + messages(13) = 39
    assert_eq!(exposed, 39);

    let commands: Vec<&str> = got
        .get("commands")
        .and_then(Value::as_array)
        .expect("ready --json must include commands")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for required in [
        "gate",
        "plan",
        "seals",
        "validate-wave",
        "seam-defect",
        "ready",
        "hook",
    ] {
        assert!(commands.contains(&required), "missing command {required}");
    }
}

fn reg(engine: &mut Engine, id: &str, parent: Option<&str>) {
    let mut fields = vec![("agent_id", json::s(id))];
    if let Some(p) = parent {
        fields.push(("parent_id", json::s(p)));
    }
    call(engine, "register_agent", obj(fields));
}

#[test]
fn ready_json_reports_all_groups_on_by_default_and_invalid_env_error() {
    let hub = Hub::new("ready-default");
    let got = ready_json_with_env(&hub, &[]);
    let tools = got.get("tools").unwrap();
    assert_eq!(tools.get("exposed").and_then(Value::as_i64), Some(64));
    assert!(tools
        .get("groups_off")
        .and_then(Value::as_array)
        .unwrap()
        .is_empty());
    assert!(tools
        .get("tools_off")
        .and_then(Value::as_array)
        .unwrap()
        .is_empty());

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_coordinationhub"));
    cmd.args(["ready", "--json", "--storage-dir"])
        .arg(&hub.store)
        .arg("--project-root")
        .arg(&hub.project)
        .current_dir(&hub.project)
        .env_remove("COORDINATIONHUB_DISABLE")
        .env_remove("COORDINATIONHUB_PROJECT_ROOT")
        .env("COORDINATIONHUB_HOUSEKEEPING", "0")
        .env("COORDINATIONHUB_TOOLS", "not_a_group");
    let out = cmd.output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let bad = json::parse(&String::from_utf8_lossy(&out.stdout)).unwrap();
    assert_eq!(bad.get("ready"), Some(&Value::Bool(false)));
    assert_eq!(bad.get("state").and_then(Value::as_str), Some("error"));
    let bad_tools = bad.get("tools").unwrap();
    assert_eq!(bad_tools.get("exposed").and_then(Value::as_i64), Some(0));
    assert!(bad_tools
        .get("error")
        .and_then(Value::as_str)
        .unwrap()
        .contains("not_a_group"));
}

// ---------------------------------------------------------------------------
// 2. validate_wave: unscoped agents, empty/missing store, caps, no store lock
// ---------------------------------------------------------------------------

#[test]
fn validate_wave_unscoped_agent_overlaps_every_other_agent() {
    let hub = Hub::new("wave-unscoped");
    let mut engine = open(&hub);

    // Explicit agents with empty scope.
    let reply = call(
        &mut engine,
        "validate_wave",
        obj(vec![(
            "agents",
            json::arr(vec![
                obj(vec![
                    ("agent_id", json::s("a")),
                    ("scope", json::arr(vec![])),
                ]),
                obj(vec![
                    ("agent_id", json::s("b")),
                    ("scope", json::arr(vec![json::s("src/")])),
                ]),
            ]),
        )]),
    );
    assert_eq!(reply.get("valid"), Some(&Value::Bool(false)), "{reply:?}");
    assert_eq!(reply.get("disjoint"), Some(&Value::Bool(false)));
    assert_eq!(
        reply
            .get("conflicts")
            .and_then(Value::as_array)
            .unwrap()
            .len(),
        1
    );
    let unscoped: Vec<&str> = reply
        .get("unscoped")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(unscoped, vec!["a"]);

    // Active agents in store: one unscoped, one scoped.
    call(
        &mut engine,
        "register_agent",
        obj(vec![("agent_id", json::s("w1"))]),
    );
    call(
        &mut engine,
        "register_agent",
        obj(vec![("agent_id", json::s("w2"))]),
    );
    call(
        &mut engine,
        "update_agent_status",
        obj(vec![
            ("agent_id", json::s("w2")),
            ("scope", json::arr(vec![json::s("tests/**")])),
        ]),
    );
    let from_store = call(&mut engine, "validate_wave", obj(vec![]));
    assert_eq!(from_store.get("valid"), Some(&Value::Bool(false)));
    assert_eq!(from_store.get("disjoint"), Some(&Value::Bool(false)));
    assert_eq!(
        from_store
            .get("conflicts")
            .and_then(Value::as_array)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn validate_wave_zero_agents_and_missing_store_are_not_a_silent_pass() {
    let hub = Hub::new("wave-empty");

    // CLI against a missing store: exit 1, valid: false, why_empty names the store.
    let out = hub.run(&["validate-wave", "--json"]);
    assert_eq!(out.code, 1, "stdout={} stderr={}", out.stdout, out.stderr);
    let parsed = json::parse(&out.stdout).unwrap();
    assert_eq!(parsed.get("valid"), Some(&Value::Bool(false)));
    let why = parsed.get("why_empty").and_then(Value::as_str).unwrap();
    assert!(why.contains("no store"), "unexpected why_empty: {why}");

    // Explicit empty agent list via MCP: valid: false with why_empty.
    let mut engine = open(&hub);
    let reply = call(
        &mut engine,
        "validate_wave",
        obj(vec![("agents", json::arr(vec![]))]),
    );
    assert_eq!(reply.get("valid"), Some(&Value::Bool(false)));
    assert!(reply.get("why_empty").and_then(Value::as_str).is_some());

    // Store exists, zero active agents: valid: false with why_empty.
    let from_empty_store = call(&mut engine, "validate_wave", obj(vec![]));
    assert_eq!(from_empty_store.get("valid"), Some(&Value::Bool(false)));
    assert!(from_empty_store
        .get("why_empty")
        .and_then(Value::as_str)
        .unwrap()
        .contains("no active agent"));
}

#[test]
fn validate_wave_enforces_input_size_caps_and_avoids_store_lock() {
    let hub = Hub::new("wave-caps");
    let mut engine = open(&hub);

    // Too many agents.
    let many: Vec<Value> = (0..=MAX_WAVE_AGENTS)
        .map(|i| {
            obj(vec![
                ("agent_id", json::s(format!("a{i}"))),
                ("scope", json::arr(vec![json::s(format!("src/m{i}/**"))])),
            ])
        })
        .collect();
    let err = engine
        .call("validate_wave", &obj(vec![("agents", json::arr(many))]))
        .unwrap_err();
    assert!(err.contains(&MAX_WAVE_AGENTS.to_string()), "{err}");

    // Too many globs total.
    let huge_scope: Vec<Value> = (0..=MAX_WAVE_GLOBS)
        .map(|i| json::s(format!("src/f{i}.rs")))
        .collect();
    let err = engine
        .call(
            "validate_wave",
            &obj(vec![(
                "agents",
                json::arr(vec![obj(vec![
                    ("agent_id", json::s("a0")),
                    ("scope", json::arr(huge_scope)),
                ])]),
            )]),
        )
        .unwrap_err();
    assert!(err.contains(&MAX_WAVE_GLOBS.to_string()), "{err}");

    // Explicit validate_wave does not acquire the store lock even while another
    // Engine holds it exclusively.
    let mut holder = open(&hub);
    holder.store.begin().unwrap();
    let reply = call(
        &mut engine,
        "validate_wave",
        obj(vec![(
            "agents",
            json::arr(vec![
                obj(vec![
                    ("agent_id", json::s("a")),
                    ("scope", json::arr(vec![json::s("src/a/**")])),
                ]),
                obj(vec![
                    ("agent_id", json::s("b")),
                    ("scope", json::arr(vec![json::s("src/b/**")])),
                ]),
            ]),
        )]),
    );
    holder.store.end();
    assert_eq!(reply.get("valid"), Some(&Value::Bool(true)));
}

// ---------------------------------------------------------------------------
// 3. Lock keys: case folding (Windows/macOS), trailing dot & \\?\ (Windows)
// ---------------------------------------------------------------------------

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn lock_keys_fold_case_for_files_not_yet_created() {
    let hub = Hub::new("lock-case");
    let mut engine = open(&hub);
    for id in ["w1", "w2"] {
        call(
            &mut engine,
            "register_agent",
            obj(vec![("agent_id", json::s(id))]),
        );
    }

    let first = call(
        &mut engine,
        "acquire_lock",
        obj(vec![
            ("document_path", json::s("src/NewFile.rs")),
            ("agent_id", json::s("w1")),
        ]),
    );
    assert_eq!(first.get("acquired"), Some(&Value::Bool(true)));

    let second = call(
        &mut engine,
        "acquire_lock",
        obj(vec![
            ("document_path", json::s("src/newfile.rs")),
            ("agent_id", json::s("w2")),
        ]),
    );
    assert_eq!(
        second.get("acquired"),
        Some(&Value::Bool(false)),
        "second lock on different-case new file must conflict: {second:?}"
    );
    assert_eq!(second.get("locked_by").and_then(Value::as_str), Some("w1"));

    let gate = hub.run(&["gate", "src/newfile.rs", "--agent-id", "w2", "--json"]);
    assert_eq!(gate.code, 1, "gate must deny: {}", gate.stdout);

    // Owner can release using the other case.
    let rel = call(
        &mut engine,
        "release_lock",
        obj(vec![
            ("document_path", json::s("src/NEWFILE.RS")),
            ("agent_id", json::s("w1")),
        ]),
    );
    assert_eq!(rel.get("released"), Some(&Value::Bool(true)), "{rel:?}");
}

#[cfg(windows)]
#[test]
fn windows_lock_keys_meet_across_trailing_dot_and_verbatim_prefix() {
    let hub = Hub::new("lock-win-forms");
    let mut engine = open(&hub);
    for id in ["w1", "w2"] {
        call(
            &mut engine,
            "register_agent",
            obj(vec![("agent_id", json::s(id))]),
        );
    }

    let first = call(
        &mut engine,
        "acquire_lock",
        obj(vec![
            ("document_path", json::s("src/NewFile.rs")),
            ("agent_id", json::s("w1")),
        ]),
    );
    assert_eq!(first.get("acquired"), Some(&Value::Bool(true)));

    // Trailing dot spelling.
    let dot = call(
        &mut engine,
        "acquire_lock",
        obj(vec![
            ("document_path", json::s("src/NewFile.rs.")),
            ("agent_id", json::s("w2")),
        ]),
    );
    assert_eq!(
        dot.get("acquired"),
        Some(&Value::Bool(false)),
        "trailing-dot form must meet the same lock: {dot:?}"
    );

    // \\?\ verbatim prefix spelling.
    let abs = hub.project.join("src").join("newfile.rs");
    let verbatim = format!(r"\\?\{}", abs.display());
    let verb = call(
        &mut engine,
        "acquire_lock",
        obj(vec![
            ("document_path", json::s(&verbatim)),
            ("agent_id", json::s("w2")),
        ]),
    );
    assert_eq!(
        verb.get("acquired"),
        Some(&Value::Bool(false)),
        "verbatim \\\\?\\ form must meet the same lock: {verb:?}"
    );

    let gate = hub.run(&["gate", &verbatim, "--agent-id", "w2", "--json"]);
    assert_eq!(
        gate.code, 1,
        "gate must deny verbatim path: {}",
        gate.stdout
    );
}

// ---------------------------------------------------------------------------
// 4. Caps that hold: seam_defect prune/no-root, depth cap on re-register
// ---------------------------------------------------------------------------

#[test]
fn seam_defect_cap_survives_prune_and_no_root_errors_without_spending_reopen() {
    let hub = Hub::new("seam-caps");
    let mut engine = open(&hub);

    let defect_args = || {
        obj(vec![
            ("seam_id", json::s("seam-api-1")),
            ("reporter_agent", json::s("w1")),
            ("conflicting_clause", json::s("field x must be int")),
            ("empirical_evidence", json::s("test failed with string")),
            ("proposed_contract_delta", json::s("parse int or str")),
            ("affected_paths", json::arr(vec![json::s("src/api/**")])),
        ])
    };

    // No root registered: must error and NOT spend the seam's one reopen.
    let no_root = engine.call("seam_defect", &defect_args()).unwrap_err();
    assert!(
        no_root.contains("no root coordinator"),
        "expected no-root error, got: {no_root}"
    );

    // Now register root + child and signal: first signal must still get REOPEN_UPSTREAM.
    call(
        &mut engine,
        "register_agent",
        obj(vec![("agent_id", json::s("lead"))]),
    );
    call(
        &mut engine,
        "register_agent",
        obj(vec![
            ("agent_id", json::s("w1")),
            ("parent_id", json::s("lead")),
        ]),
    );
    let first = call(&mut engine, "seam_defect", defect_args());
    assert_eq!(
        first.get("action").and_then(Value::as_str),
        Some("REOPEN_UPSTREAM")
    );
    assert_eq!(first.get("reopen_count").and_then(Value::as_i64), Some(1));

    // Prune all notifications (max_entries = 0) and signal again: must HALT_ESCALATE.
    let prune = hub.run(&["prune-notifications", "--max-entries", "0"]);
    assert_eq!(prune.code, 0, "stderr={}", prune.stderr);

    let second = call(&mut engine, "seam_defect", defect_args());
    assert_eq!(
        second.get("action").and_then(Value::as_str),
        Some("HALT_ESCALATE"),
        "prune-notifications must not reset reopen cap: {second:?}"
    );
    assert_eq!(second.get("reopen_count").and_then(Value::as_i64), Some(2));
}

#[test]
fn reregistering_without_parent_id_does_not_reset_depth() {
    let hub = Hub::new("depth-rereg");
    let mut engine = open(&hub);
    reg(&mut engine, "d0", None);
    reg(&mut engine, "d1", Some("d0"));
    reg(&mut engine, "d2", Some("d1"));

    // Deregister d2 and re-register without parent_id: must keep parent d1 (depth 2).
    call(
        &mut engine,
        "deregister_agent",
        obj(vec![("agent_id", json::s("d2"))]),
    );
    reg(&mut engine, "d2", None);

    // Spawning d3 under d2 must still be rejected for exceeding depth 2.
    let err = engine
        .call(
            "register_agent",
            &obj(vec![
                ("agent_id", json::s("d3")),
                ("parent_id", json::s("d2")),
            ]),
        )
        .unwrap_err();
    assert!(err.contains("max_coordinator_depth"), "{err}");
}

// ---------------------------------------------------------------------------
// 5. Gate refusal names declared scope and what to do next
// ---------------------------------------------------------------------------

#[test]
fn gate_scope_refusal_says_what_to_do_next() {
    let hub = Hub::new("gate-reason");
    let mut engine = open(&hub);
    call(
        &mut engine,
        "register_agent",
        obj(vec![("agent_id", json::s("w1"))]),
    );
    call(
        &mut engine,
        "update_agent_status",
        obj(vec![
            ("agent_id", json::s("w1")),
            ("scope", json::arr(vec![json::s("src/api/**")])),
        ]),
    );

    let out = hub.run(&["gate", "src/other.rs", "--agent-id", "w1", "--json"]);
    assert_eq!(out.code, 1);
    let parsed = json::parse(&out.stdout).unwrap();
    let reason = parsed.get("reason").and_then(Value::as_str).unwrap();
    assert!(
        !reason.contains("attempted to lock"),
        "gate reason should not say 'attempted to lock': {reason}"
    );
    assert!(
        reason.contains("src/api/**") && reason.contains("update_agent_status"),
        "gate reason must state declared scope and next step: {reason}"
    );
}
