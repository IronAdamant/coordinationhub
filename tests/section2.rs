//! Section 2 (1.7.0) tests:
//! - 2.2.1 + Bonus #4: gate enforces scope_violation without acquire_lock,
//!   relative lock/scope paths anchor against --project-root, and
//!   register_agent caps lineage depth at max_coordinator_depth = 2
//!   (D0 -> D1 -> D2 -> STOP) with strict acyclicity and valid parent chains.
//! - 2.2.2: pre-wave static write_set disjointness (validate_wave MCP + CLI)
//!   and typed SEAM_DEFECT_SIGNAL alerts (seam_defect MCP + CLI) with
//!   reopen_count <= 1 and HALT_ESCALATE on a second signal.

mod common;

use common::{tool_text, Hub};
use coordinationhub::act_lock::globs_overlap;
use coordinationhub::groups::Surface;
use coordinationhub::json::{self, Value};
use coordinationhub::{house, util, Engine};
use std::path::PathBuf;
use std::process::Command;

fn engine(name: &str) -> (Engine, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "chub-s2-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("proj")).unwrap();
    let opened = Engine::open(Some(&dir.join("store")), Some(&dir.join("proj")), "hub").unwrap();
    (opened, dir)
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    json::obj(pairs)
}

fn ok(engine: &mut Engine, tool: &str, args: Value) -> Value {
    engine
        .call(tool, &args)
        .unwrap_or_else(|err| panic!("{tool}: {err}"))
}

fn err(engine: &mut Engine, tool: &str, args: Value) -> String {
    match engine.call(tool, &args) {
        Ok(value) => panic!("{tool} should fail, got {}", json::dumps(&value)),
        Err(e) => e,
    }
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no {key} in {}", json::dumps(value)))
}

fn register(engine: &mut Engine, id: &str, parent: Option<&str>) -> Value {
    let mut pairs = vec![("agent_id", json::s(id))];
    if let Some(p) = parent {
        pairs.push(("parent_id", json::s(p)));
    }
    ok(engine, "register_agent", obj(pairs))
}

fn set_scope(engine: &mut Engine, id: &str, scope: &[&str]) {
    let list: Vec<Value> = scope.iter().map(|s| json::s(*s)).collect();
    let reply = ok(
        engine,
        "update_agent_status",
        obj(vec![("agent_id", json::s(id)), ("scope", json::arr(list))]),
    );
    assert_eq!(reply.get("updated"), Some(&json::b(true)));
}

// ------------------------------------------------------------------
// 2.2.1 + Bonus #4: gate scope enforcement without acquire_lock
// ------------------------------------------------------------------

#[test]
fn gate_enforces_declared_scope_without_prior_lock() {
    let hub = Hub::new("gatescope");
    hub.run(&["register", "lead"]);
    hub.run(&["register", "w1", "--parent-id", "lead"]);
    hub.mcp(&[(
        "update_agent_status",
        obj(vec![
            ("agent_id", json::s("w1")),
            (
                "scope",
                json::arr(vec![
                    json::s("src/auth"),
                    json::s("src/net/*.rs"),
                    json::s("docs/**"),
                ]),
            ),
        ]),
    )]);
    let journal = hub.store.join("coordination.jsonl");
    let before = std::fs::read(&journal).unwrap();

    // Paths inside declared prefix/glob scope are allowed (no lock acquired).
    for allowed in ["src/auth/login.rs", "src/net/http.rs", "docs/a/b/guide.md"] {
        let out = hub.run(&["gate", allowed, "--agent-id", "w1", "--json"]);
        assert_eq!(
            (out.code, out.stdout.trim()),
            (0, r#"{"allow":true}"#),
            "{allowed}: {}{}",
            out.stdout,
            out.stderr
        );
    }

    // Paths outside scope are denied even when no agent holds any lock.
    for denied in [
        "src/billing/charge.rs",
        "src/auth_v2/login.rs",
        "src/net/sub/deep.rs",
    ] {
        let out = hub.run(&["gate", denied, "--agent-id", "w1", "--json"]);
        assert_eq!(out.code, 1, "{denied}: {}", out.stdout);
        let val = json::parse(&out.stdout).unwrap();
        assert_eq!(val.get("allow"), Some(&json::b(false)));
        assert!(
            val.get("scope_violation").is_some(),
            "{denied}: {}",
            out.stdout
        );
        let sv = val.get("scope_violation").unwrap();
        assert_eq!(text(sv, "attempted_path"), denied);
        assert!(
            text(&val, "reason").contains("declared scope"),
            "{}",
            out.stdout
        );
    }

    // Readable text output also exits 1 with the scope message.
    let plain = hub.run(&["gate", "src/billing/charge.rs", "--agent-id", "w1"]);
    assert_eq!(plain.code, 1);
    assert!(plain.stdout.contains("declared scope"), "{}", plain.stdout);

    // An unscoped agent is unaffected.
    let free = hub.run(&[
        "gate",
        "src/billing/charge.rs",
        "--agent-id",
        "lead",
        "--json",
    ]);
    assert_eq!((free.code, free.stdout.trim()), (0, r#"{"allow":true}"#));

    // Read-only invariant: journal bytes unchanged.
    assert_eq!(std::fs::read(&journal).unwrap(), before);
}

// ------------------------------------------------------------------
// Bonus #4: relative lock and scope paths anchor to --project-root
// ------------------------------------------------------------------

#[test]
fn relative_lock_and_scope_paths_anchor_to_project_root_not_cwd() {
    let hub = Hub::new("anchor");
    let other_cwd = hub.store.parent().unwrap().join("other-cwd");
    let third_cwd = hub.store.parent().unwrap().join("third-cwd");
    std::fs::create_dir_all(&other_cwd).unwrap();
    std::fs::create_dir_all(&third_cwd).unwrap();

    // Direct normalize_path check: relative path anchored to project_root.
    assert_eq!(
        util::normalize_path("src/auth/login.rs", Some(&hub.project)),
        "src/auth/login.rs"
    );
    assert_eq!(
        util::normalize_path("./src\\auth\\login.rs", Some(&hub.project)),
        "src/auth/login.rs"
    );
    assert_eq!(
        util::normalize_path(
            &hub.project
                .join("src")
                .join("auth")
                .join("login.rs")
                .display()
                .to_string(),
            Some(&hub.project)
        ),
        "src/auth/login.rs"
    );

    hub.run(&["register", "w1"]);
    hub.run(&["register", "w2"]);
    hub.mcp(&[(
        "update_agent_status",
        obj(vec![
            ("agent_id", json::s("w1")),
            ("scope", json::arr(vec![json::s("src/auth/**")])),
        ]),
    )]);

    // Acquire lock using a relative path from a completely different CWD.
    let locked = Command::new(env!("CARGO_BIN_EXE_coordinationhub"))
        .current_dir(&other_cwd)
        .args([
            "acquire-lock",
            "src/auth/token.rs",
            "w1",
            "--json",
            "--storage-dir",
        ])
        .arg(&hub.store)
        .arg("--project-root")
        .arg(&hub.project)
        .env("COORDINATIONHUB_HOUSEKEEPING", "0")
        .output()
        .unwrap();
    assert_eq!(
        locked.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&locked.stderr)
    );
    let parsed = json::parse(&String::from_utf8_lossy(&locked.stdout)).unwrap();
    assert_eq!(parsed.get("acquired"), Some(&json::b(true)));
    assert_eq!(text(&parsed, "document_path"), "src/auth/token.rs");

    // Gate from a third CWD sees w1's lock on the same relative path.
    let blocked = Command::new(env!("CARGO_BIN_EXE_coordinationhub"))
        .current_dir(&third_cwd)
        .args([
            "gate",
            "src/auth/token.rs",
            "--agent-id",
            "w2",
            "--json",
            "--storage-dir",
        ])
        .arg(&hub.store)
        .arg("--project-root")
        .arg(&hub.project)
        .env("COORDINATIONHUB_HOUSEKEEPING", "0")
        .output()
        .unwrap();
    assert_eq!(blocked.status.code(), Some(1));
    let bval = json::parse(&String::from_utf8_lossy(&blocked.stdout)).unwrap();
    assert_eq!(text(&bval, "locked_by"), "w1");

    // Gate from another CWD enforces w1's relative scope and blocks escape via "..".
    for (rel, want_code) in [
        ("src/auth/mod.rs", 0),
        ("src/net/x.rs", 1),
        ("../outside.rs", 1),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_coordinationhub"))
            .current_dir(&third_cwd)
            .args(["gate", rel, "--agent-id", "w1", "--json", "--storage-dir"])
            .arg(&hub.store)
            .arg("--project-root")
            .arg(&hub.project)
            .env("COORDINATIONHUB_HOUSEKEEPING", "0")
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(want_code),
            "{rel}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

// ------------------------------------------------------------------
// 2.2.1: max_coordinator_depth = 2 (D0 -> D1 -> D2 -> STOP) & acyclicity
// ------------------------------------------------------------------

#[test]
fn register_enforces_depth_cap_acyclicity_and_valid_parent_chains() {
    let (mut e, _dir) = engine("depth");
    register(&mut e, "d0", None);
    register(&mut e, "d1", Some("d0"));
    register(&mut e, "d2", Some("d1"));

    // Depth 3 is rejected and leaves state untouched.
    let msg = err(
        &mut e,
        "register_agent",
        obj(vec![
            ("agent_id", json::s("d3")),
            ("parent_id", json::s("d2")),
        ]),
    );
    assert!(
        msg.contains("max_coordinator_depth") && msg.contains("depth 3"),
        "{msg}"
    );
    assert!(e.store.state.agent("d3").is_none());

    // Self-parenting is rejected.
    let msg = err(
        &mut e,
        "register_agent",
        obj(vec![
            ("agent_id", json::s("self")),
            ("parent_id", json::s("self")),
        ]),
    );
    assert!(msg.contains("self-parenting"), "{msg}");

    // Cycles (2-node and 3-node) are rejected.
    let msg = err(
        &mut e,
        "register_agent",
        obj(vec![
            ("agent_id", json::s("d0")),
            ("parent_id", json::s("d1")),
        ]),
    );
    assert!(msg.contains("cycle"), "{msg}");
    let msg = err(
        &mut e,
        "register_agent",
        obj(vec![
            ("agent_id", json::s("d0")),
            ("parent_id", json::s("d2")),
        ]),
    );
    assert!(msg.contains("cycle"), "{msg}");

    // Empty and unregistered/dangling parents are rejected.
    let msg = err(
        &mut e,
        "register_agent",
        obj(vec![
            ("agent_id", json::s("e1")),
            ("parent_id", json::s("")),
        ]),
    );
    assert!(msg.contains("empty"), "{msg}");
    let msg = err(
        &mut e,
        "register_agent",
        obj(vec![
            ("agent_id", json::s("orphan")),
            ("parent_id", json::s("ghost")),
        ]),
    );
    assert!(msg.contains("not registered"), "{msg}");

    // Re-parenting a coordinator with active children cannot push them past D2.
    register(&mut e, "b0", None);
    register(&mut e, "b1", Some("b0"));
    let msg = err(
        &mut e,
        "register_agent",
        obj(vec![
            ("agent_id", json::s("b0")),
            ("parent_id", json::s("d1")),
        ]),
    );
    assert!(
        msg.contains("max_coordinator_depth") && msg.contains("depth 3"),
        "{msg}"
    );

    // Pre-existing dangling ancestor or cycle in journal is rejected safely.
    e.store.begin().unwrap();
    let now = util::now();
    for (id, parent) in [("dang", "missing"), ("cyc-a", "cyc-b"), ("cyc-b", "cyc-a")] {
        e.store.state.agents.push(coordinationhub::db::Agent {
            agent_id: id.into(),
            parent_id: Some(parent.into()),
            worktree_root: ".".into(),
            pid: 1,
            started_at: now,
            last_heartbeat: now,
            status: "active".into(),
            raw_ide_id: None,
            ide_vendor: None,
            stop_requested_at: None,
        });
    }
    e.store.commit().unwrap();
    e.store.end();
    let msg = err(
        &mut e,
        "register_agent",
        obj(vec![
            ("agent_id", json::s("k1")),
            ("parent_id", json::s("dang")),
        ]),
    );
    assert!(msg.contains("unregistered ancestor"), "{msg}");
    let msg = err(
        &mut e,
        "register_agent",
        obj(vec![
            ("agent_id", json::s("k2")),
            ("parent_id", json::s("cyc-a")),
        ]),
    );
    assert!(msg.contains("cycle"), "{msg}");

    // CLI rejects depth > 2 with exit 1.
    let hub = Hub::new("depthcli");
    assert_eq!(hub.run(&["register", "r0"]).code, 0);
    assert_eq!(hub.run(&["register", "r1", "--parent-id", "r0"]).code, 0);
    assert_eq!(hub.run(&["register", "r2", "--parent-id", "r1"]).code, 0);
    let r3 = hub.run(&["register", "r3", "--parent-id", "r2"]);
    assert_eq!(r3.code, 1);
    assert!(r3.stderr.contains("max_coordinator_depth"), "{}", r3.stderr);
}

// ------------------------------------------------------------------
// 2.2.2: pre-wave static write_set disjointness (validate_wave)
// ------------------------------------------------------------------

#[test]
fn globs_overlap_is_exact_across_wildcards_and_prefixes() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let r = Some(root.as_path());
    // Disjoint pairs
    assert!(!globs_overlap("src/auth/**", "src/net/**", r));
    assert!(!globs_overlap("src/*.rs", "src/*.md", r));
    assert!(!globs_overlap("src/*.rs", "src/sub/*.rs", r));
    assert!(!globs_overlap("src/auth", "src/auth_v2/a.rs", r));
    assert!(!globs_overlap("src/a?.rs", "src/abc.rs", r));
    assert!(!globs_overlap("src/a*b.rs", "src/a*c.rs", r));
    // Overlapping pairs
    assert!(globs_overlap("src/auth", "src/auth/login.rs", r));
    assert!(globs_overlap("src/**/*.rs", "src/auth/**", r));
    assert!(globs_overlap("src/foo*.rs", "src/*bar.rs", r));
    assert!(globs_overlap("src/a?.rs", "src/ab*", r));
    assert!(globs_overlap("**", "docs/readme.md", r));
    assert!(globs_overlap(".", "src/main.rs", r));
    assert!(globs_overlap(
        &root.join("src/a.rs").display().to_string(),
        "src/a.rs",
        r
    ));
}

#[test]
fn validate_wave_mcp_and_cli_report_disjoint_and_overlapping_pairs() {
    let (mut e, _dir) = engine("wave");
    let clean = ok(
        &mut e,
        "validate_wave",
        obj(vec![(
            "agents",
            json::arr(vec![
                obj(vec![
                    ("agent_id", json::s("w1")),
                    ("scope", json::arr(vec![json::s("src/auth/**")])),
                ]),
                obj(vec![
                    ("agent_id", json::s("w2")),
                    ("scope", json::arr(vec![json::s("src/net/**")])),
                ]),
                obj(vec![
                    ("agent_id", json::s("w3")),
                    ("scope", json::arr(vec![json::s("docs/*.md")])),
                ]),
            ]),
        )]),
    );
    assert_eq!(clean.get("valid"), Some(&json::b(true)));
    assert_eq!(clean.get("disjoint"), Some(&json::b(true)));
    assert_eq!(clean.get("checked_agents"), Some(&json::i(3)));
    assert_eq!(
        clean
            .get("conflicts")
            .and_then(Value::as_array)
            .map(|a| a.len()),
        Some(0)
    );

    let clash = ok(
        &mut e,
        "validate_wave",
        obj(vec![(
            "agents",
            json::arr(vec![
                obj(vec![
                    ("agent_id", json::s("w1")),
                    ("scope", json::arr(vec![json::s("src/**/*.rs")])),
                ]),
                obj(vec![
                    ("agent_id", json::s("w2")),
                    ("scope", json::arr(vec![json::s("src/auth/login.rs")])),
                ]),
            ]),
        )]),
    );
    assert_eq!(clash.get("valid"), Some(&json::b(false)));
    assert_eq!(clash.get("disjoint"), Some(&json::b(false)));
    let conflicts = clash.get("conflicts").and_then(Value::as_array).unwrap();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(text(&conflicts[0], "agent_a"), "w1");
    assert_eq!(text(&conflicts[0], "scope_a"), "src/**/*.rs");
    assert_eq!(text(&conflicts[0], "agent_b"), "w2");
    assert_eq!(text(&conflicts[0], "scope_b"), "src/auth/login.rs");

    // Omitting `agents` checks currently registered active scoped agents.
    register(&mut e, "a1", None);
    register(&mut e, "a2", None);
    set_scope(&mut e, "a1", &["src/core/**"]);
    set_scope(&mut e, "a2", &["src/core/db.rs"]);
    let live = ok(&mut e, "validate_wave", obj(vec![]));
    assert_eq!(live.get("valid"), Some(&json::b(false)));
    assert_eq!(live.get("checked_agents"), Some(&json::i(2)));

    // Duplicate agent_id is refused.
    let dup = err(
        &mut e,
        "validate_wave",
        obj(vec![(
            "agents",
            json::arr(vec![
                obj(vec![
                    ("agent_id", json::s("w1")),
                    ("scope", json::arr(vec![json::s("a")])),
                ]),
                obj(vec![
                    ("agent_id", json::s("w1")),
                    ("scope", json::arr(vec![json::s("b")])),
                ]),
            ]),
        )]),
    );
    assert!(dup.contains("appears twice"), "{dup}");

    // CLI validate-wave creates no store and exits 0/1/2 cleanly.
    let hub = Hub::new("wavecli");
    let ok_cli = hub.run(&[
        "validate-wave",
        "--agent",
        "w1=src/auth/**",
        "--agent",
        "w2=src/net/**",
        "--json",
    ]);
    assert_eq!(ok_cli.code, 0, "{}", ok_cli.stderr);
    assert!(!hub.store.join("coordination.jsonl").exists());

    let bad_cli = hub.run(&[
        "validate-wave",
        "--agent",
        "w1=src/auth/**",
        "--agent",
        "w2=src/auth/login.rs",
        "--json",
    ]);
    assert_eq!(bad_cli.code, 1);
    let parsed = json::parse(&bad_cli.stdout).unwrap();
    assert_eq!(parsed.get("valid"), Some(&json::b(false)));

    let spec = hub.project.join("wave.json");
    std::fs::write(
        &spec,
        r#"{"agents":[{"agent_id":"x","scope":["a/*"]},{"agent_id":"y","scope":["b/*"]}]}"#,
    )
    .unwrap();
    assert_eq!(
        hub.run(&["validate-wave", "--spec", &spec.display().to_string()])
            .code,
        0
    );
    assert_eq!(
        hub.run_bare(&["validate-wave", "--agent", "bad"], None)
            .code,
        2
    );
}

// ------------------------------------------------------------------
// 2.2.2: Contract 8 SEAM_DEFECT_SIGNAL & reopen_count <= 1
// ------------------------------------------------------------------

#[test]
fn seam_defect_notifies_root_caps_reopen_at_one_and_persists() {
    let (mut e, dir) = engine("seam");
    register(&mut e, "lead", None);
    register(&mut e, "w1", Some("lead"));
    register(&mut e, "w2", Some("lead"));
    register(&mut e, "w3", Some("lead"));
    set_scope(&mut e, "w1", &["src/memory/**"]);
    set_scope(&mut e, "w2", &["src/net/**"]);
    set_scope(&mut e, "w3", &["docs/**"]);

    let args = obj(vec![
        ("seam_id", json::s("memory-arena-lease-v1")),
        ("reporter_agent", json::s("w2")),
        ("reporter_wave", json::s("wave-2")),
        (
            "conflicting_clause",
            json::s("preconditions[1]: caller does not hold Session::mu"),
        ),
        (
            "empirical_evidence",
            json::s("src/net/session.rs:214 holds Session::mu during teardown"),
        ),
        (
            "proposed_contract_delta",
            json::s("Add acquire_deferred() lock-independent path"),
        ),
        (
            "affected_paths",
            json::arr(vec![json::s("src/memory/arena.rs")]),
        ),
    ]);

    // 1st signal: REOPEN_UPSTREAM, notifies lead, names affected peer w1, suggests plan_supersede.
    let first = ok(&mut e, "seam_defect", args.clone());
    assert_eq!(text(&first, "signal"), "SEAM_DEFECT_SIGNAL");
    assert_eq!(text(&first, "seam_id"), "memory-arena-lease-v1");
    assert_eq!(text(&first, "reporter_agent"), "w2");
    assert_eq!(text(&first, "reporter_wave"), "wave-2");
    assert_eq!(first.get("reopen_count"), Some(&json::i(1)));
    assert_eq!(first.get("reopen_allowed"), Some(&json::b(true)));
    assert_eq!(text(&first, "action"), "REOPEN_UPSTREAM");
    assert_eq!(
        json::dumps(first.get("notified_roots").unwrap()),
        r#"["lead"]"#
    );
    assert_eq!(
        json::dumps(first.get("affected_peers").unwrap()),
        r#"["w1"]"#
    );

    // Lead received an unread SEAM_DEFECT_SIGNAL message.
    let inbox = ok(
        &mut e,
        "manage_messages",
        obj(vec![
            ("action", json::s("get")),
            ("agent_id", json::s("lead")),
            ("unread_only", json::b(true)),
        ]),
    );
    let msgs = inbox.get("messages").and_then(Value::as_array).unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(text(&msgs[0], "message_type"), "SEAM_DEFECT_SIGNAL");

    // Root uses suggested_plan_supersede directly to gate affected paths.
    let sug = first.get("suggested_plan_supersede").unwrap();
    ok(
        &mut e,
        "plan_supersede",
        obj(vec![
            ("agent_id", json::s("lead")),
            ("slug", sug.get("slug").unwrap().clone()),
            ("paths", sug.get("paths").unwrap().clone()),
            ("replaced_by", sug.get("replaced_by").unwrap().clone()),
            ("reason", sug.get("reason").unwrap().clone()),
        ]),
    );
    let blocked = ok(
        &mut e,
        "acquire_lock",
        obj(vec![
            ("document_path", json::s("src/memory/arena.rs")),
            ("agent_id", json::s("w1")),
        ]),
    );
    assert_eq!(blocked.get("acquired"), Some(&json::b(false)));
    assert_eq!(text(&blocked, "superseded"), "memory-arena-lease-v1");

    // Survives compaction, event pruning, and reopen.
    e.store.begin().unwrap();
    house::prune_before(&mut e.store.state, util::now() + 3600.0);
    e.store.compact().unwrap();
    e.store.end();
    drop(e);

    let mut reopened =
        Engine::open(Some(&dir.join("store")), Some(&dir.join("proj")), "hub").unwrap();
    // 2nd signal on the same seam_id transitions to HALT_ESCALATE (reopen rejected).
    let second = ok(&mut reopened, "seam_defect", args);
    assert_eq!(second.get("reopen_count"), Some(&json::i(2)));
    assert_eq!(second.get("reopen_allowed"), Some(&json::b(false)));
    assert_eq!(text(&second, "action"), "HALT_ESCALATE");
    assert_eq!(second.get("escalate_human"), Some(&json::b(true)));
    assert!(second.get("suggested_plan_supersede").is_none());
    assert!(text(&second, "error").contains("HALT_ESCALATE"));

    // A different seam_id still gets reopen_count = 1.
    let other = ok(
        &mut reopened,
        "seam_defect",
        obj(vec![
            ("seam_id", json::s("other-seam-v1")),
            ("reporter_agent", json::s("w2")),
            ("conflicting_clause", json::s("clause")),
            ("empirical_evidence", json::s("evidence")),
            ("proposed_contract_delta", json::s("delta")),
            ("affected_paths", json::arr(vec![json::s("src/net/x.rs")])),
        ]),
    );
    assert_eq!(other.get("reopen_count"), Some(&json::i(1)));
    assert_eq!(other.get("reopen_allowed"), Some(&json::b(true)));
}

#[test]
fn seam_defect_cli_and_mem_harness_disable_compatibility() {
    let hub = Hub::new("seamcli");
    hub.run(&["register", "lead"]);
    hub.run(&["register", "w2", "--parent-id", "lead"]);

    let common_args = [
        "seam-defect",
        "--seam-id",
        "arena-v1",
        "--reporter",
        "w2",
        "--wave",
        "wave-2",
        "--clause",
        "no lock held",
        "--evidence",
        "session.rs:214 holds lock",
        "--delta",
        "add deferred path",
        "--path",
        "src/memory/arena.rs",
        "--json",
    ];
    let first = hub.run(&common_args);
    assert_eq!(first.code, 0, "{}{}", first.stdout, first.stderr);
    let fval = json::parse(&first.stdout).unwrap();
    assert_eq!(text(&fval, "action"), "REOPEN_UPSTREAM");

    let second = hub.run(&common_args);
    assert_eq!(second.code, 1, "{}{}", second.stdout, second.stderr);
    let sval = json::parse(&second.stdout).unwrap();
    assert_eq!(text(&sval, "action"), "HALT_ESCALATE");
    assert_eq!(sval.get("reopen_count"), Some(&json::i(2)));

    // Missing required flags exit 2.
    assert_eq!(
        hub.run_bare(&["seam-defect", "--seam-id", "x"], None).code,
        2
    );

    // Top-level --help stays unchanged (goldens preserved).
    let help = hub.run_bare(&["--help"], None);
    assert!(!help.stdout.contains("validate-wave") && !help.stdout.contains("seam-defect"));

    // Mem-Harness default-harness.json disabled list remains 100% valid (ignored_disable == 0).
    let mh_disable = "agents,get_lock_status,admin_locks,wait_for_locks,get_conflicts,get_contention_hotspots,manage_work_intents,refresh_lock,acknowledge_broadcast,wait_for_broadcast_acks,cancel_handoff,notify_change,diagnostics,tasks,spawn";
    let surface = Surface::parse(None, Some(mh_disable)).expect("Mem-Harness disable list valid");
    assert!(surface.allows("validate_wave"));
    assert!(surface.allows("seam_defect"));

    // MCP smoke check for both new tools.
    let replies = hub.mcp(&[(
        "validate_wave",
        obj(vec![(
            "agents",
            json::arr(vec![obj(vec![
                ("agent_id", json::s("w1")),
                ("scope", json::arr(vec![json::s("src/a.rs")])),
            ])]),
        )]),
    )]);
    let (body, is_err) = tool_text(&replies[0]);
    assert!(!is_err && body.contains("\"valid\":true"), "{body}");
}
