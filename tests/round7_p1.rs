//! Regression tests for Pass 1 adversarial review findings on `r6-hub`.

mod common;

use common::Hub;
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

fn reg(engine: &mut Engine, id: &str, parent: Option<&str>) {
    let mut fields = vec![("agent_id", json::s(id))];
    if let Some(p) = parent {
        fields.push(("parent_id", json::s(p)));
    }
    call(engine, "register_agent", obj(fields));
}

// 1. Depth cap cannot be bypassed by reparenting to a shallower ancestor or deregistering parent.
#[test]
fn depth_cap_holds_across_reparent_and_parent_deregister() {
    let hub = Hub::new("p1-depth");
    let mut engine = open(&hub);
    reg(&mut engine, "d0", None);
    reg(&mut engine, "d1", Some("d0"));
    reg(&mut engine, "d2", Some("d1"));

    // Reparenting d2 directly to d0 (depth 2 -> depth 1) must be refused.
    let err = engine
        .call(
            "register_agent",
            &obj(vec![
                ("agent_id", json::s("d2")),
                ("parent_id", json::s("d0")),
            ]),
        )
        .unwrap_err();
    assert!(err.contains("cannot re-parent"), "{err}");

    // Deregistering d1 orphans d2 to d0, but d2's recorded depth is still 2:
    // spawning d3 beneath d2 must still be refused.
    call(
        &mut engine,
        "deregister_agent",
        obj(vec![("agent_id", json::s("d1"))]),
    );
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

// 2. Windows NTFS ADS (`::$DATA`, `:stream`) and lowercase `\\?\unc\` meet the same lock/intent.
#[cfg(windows)]
#[test]
fn windows_ntfs_ads_and_intents_meet_the_same_lock() {
    let hub = Hub::new("p1-ads");
    std::fs::create_dir_all(hub.project.join("src")).unwrap();
    std::fs::write(hub.project.join("src").join("Existing.rs"), "fn a() {}\n").unwrap();
    let mut engine = open(&hub);
    reg(&mut engine, "w1", None);
    reg(&mut engine, "w2", None);

    for path in ["Src/NewFile.rs", "src/Existing.rs"] {
        let got = call(
            &mut engine,
            "acquire_lock",
            obj(vec![
                ("document_path", json::s(path)),
                ("agent_id", json::s("w1")),
            ]),
        );
        assert_eq!(got.get("acquired"), Some(&Value::Bool(true)));
    }

    for alias in [
        "src/newfile.rs::$DATA",
        "src/newfile.rs:stream",
        "src/existing.rs:stream",
        "src/existing.rs::$DATA",
    ] {
        let gate = hub.run(&["gate", alias, "--agent-id", "w2", "--json"]);
        assert_eq!(gate.code, 1, "gate allowed ADS {alias}: {}", gate.stdout);
        let lock = call(
            &mut engine,
            "acquire_lock",
            obj(vec![
                ("document_path", json::s(alias)),
                ("agent_id", json::s("w2")),
            ]),
        );
        assert_eq!(
            lock.get("acquired"),
            Some(&Value::Bool(false)),
            "acquire_lock allowed ADS {alias}: {lock:?}"
        );
    }

    // Work intents also fold case when clearing.
    call(
        &mut engine,
        "manage_work_intents",
        obj(vec![
            ("action", json::s("declare")),
            ("agent_id", json::s("w1")),
            ("document_path", json::s("src/NewFile.rs")),
            ("intent", json::s("editing")),
        ]),
    );
    let cleared = call(
        &mut engine,
        "manage_work_intents",
        obj(vec![
            ("action", json::s("clear")),
            ("agent_id", json::s("w1")),
            ("document_path", json::s("src/newfile.rs")),
        ]),
    );
    assert_eq!(cleared.get("rows_cleared").and_then(Value::as_i64), Some(1));
}

// 3. Glob CPU DoS resistance (validate_wave + gate) and store-backed glob length cap.
#[test]
fn glob_dos_and_store_backed_glob_length_cap() {
    let hub = Hub::new("p1-glob-dos");
    let mut engine = open(&hub);

    // 2 agents x 50 globs of 402 chars ("a*"*200 + "xN"): must finish quickly.
    let make_globs = |tag: &str| -> Value {
        let base = "a*".repeat(200);
        json::arr(
            (0..50)
                .map(|i| json::s(format!("{base}{tag}{i}")))
                .collect(),
        )
    };
    let start = std::time::Instant::now();
    let reply = call(
        &mut engine,
        "validate_wave",
        obj(vec![(
            "agents",
            json::arr(vec![
                obj(vec![("agent_id", json::s("a")), ("scope", make_globs("x"))]),
                obj(vec![("agent_id", json::s("b")), ("scope", make_globs("y"))]),
            ]),
        )]),
    );
    assert_eq!(reply.get("valid"), Some(&Value::Bool(true)));
    assert!(
        start.elapsed().as_secs() < 2,
        "validate_wave took {:?}",
        start.elapsed()
    );

    // Store-backed validate_wave must also enforce MAX_WAVE_GLOB_CHARS.
    reg(&mut engine, "long-scope", None);
    let huge = "a".repeat(1200);
    call(
        &mut engine,
        "update_agent_status",
        obj(vec![
            ("agent_id", json::s("long-scope")),
            ("scope", json::arr(vec![json::s(huge)])),
        ]),
    );
    let err = engine.call("validate_wave", &obj(vec![])).unwrap_err();
    assert!(err.contains("1024"), "{err}");

    // gate with 15 `**` segments in a superseded area must finish immediately.
    reg(&mut engine, "lead", None);
    let many_stars = format!("{}end.rs", "**/".repeat(15));
    call(
        &mut engine,
        "plan_supersede",
        obj(vec![
            ("agent_id", json::s("lead")),
            ("slug", json::s("deep-stars")),
            ("paths", json::arr(vec![json::s(many_stars)])),
            ("replaced_by", json::s("file:v2/end.rs")),
            ("reason", json::s("moved")),
        ]),
    );
    let gate_start = std::time::Instant::now();
    let gate = hub.run(&[
        "gate",
        "a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/other.rs",
        "--agent-id",
        "lead",
        "--json",
    ]);
    assert_eq!(gate.code, 0, "{}", gate.stdout);
    assert!(
        gate_start.elapsed().as_secs() < 2,
        "gate took {:?}",
        gate_start.elapsed()
    );
}

// 4. Single unscoped agent and empty wave never report disjoint: true.
#[test]
fn validate_wave_single_unscoped_and_empty_are_not_disjoint() {
    let hub = Hub::new("p1-unscoped-one");
    let mut engine = open(&hub);

    let one = call(
        &mut engine,
        "validate_wave",
        obj(vec![(
            "agents",
            json::arr(vec![obj(vec![
                ("agent_id", json::s("solo")),
                ("scope", json::arr(vec![])),
            ])]),
        )]),
    );
    assert_eq!(one.get("valid"), Some(&Value::Bool(false)));
    assert_eq!(one.get("disjoint"), Some(&Value::Bool(false)));

    let cli = hub.run(&[
        "validate-wave",
        "--spec-json",
        r#"[{"agent_id":"solo","scope":[]}]"#,
    ]);
    assert_eq!(cli.code, 1, "stdout={}", cli.stdout);
    assert!(cli.stdout.contains("declared no scope"), "{}", cli.stdout);

    let empty = call(
        &mut engine,
        "validate_wave",
        obj(vec![("agents", json::arr(vec![]))]),
    );
    assert_eq!(empty.get("valid"), Some(&Value::Bool(false)));
    assert_eq!(empty.get("disjoint"), Some(&Value::Bool(false)));
}

// 5. seam_defect does not self-notify an orphaned worker after root deregisters.
#[test]
fn seam_defect_does_not_self_notify_after_root_deregisters() {
    let hub = Hub::new("p1-seam-self");
    let mut engine = open(&hub);
    reg(&mut engine, "lead", None);
    reg(&mut engine, "w1", Some("lead"));
    call(
        &mut engine,
        "deregister_agent",
        obj(vec![("agent_id", json::s("lead"))]),
    );

    let defect_args = obj(vec![
        ("seam_id", json::s("seam-orphan")),
        ("reporter_agent", json::s("w1")),
        ("conflicting_clause", json::s("clause")),
        ("empirical_evidence", json::s("evidence")),
        ("proposed_contract_delta", json::s("delta")),
        ("affected_paths", json::arr(vec![json::s("src/**")])),
    ]);
    let err = engine.call("seam_defect", &defect_args).unwrap_err();
    assert!(err.contains("no root coordinator"), "{err}");

    // Re-registering lead lets the first real signal succeed with reopen_count=1.
    reg(&mut engine, "lead", None);
    let ok = call(&mut engine, "seam_defect", defect_args);
    assert_eq!(
        ok.get("action").and_then(Value::as_str),
        Some("REOPEN_UPSTREAM")
    );
    assert_eq!(ok.get("reopen_count").and_then(Value::as_i64), Some(1));
}

// 6. ready --json reports both allow-list and disable hints, and names GEMINI.md when used.
#[test]
fn ready_json_reports_double_disable_and_gemini_md_filename() {
    let hub = Hub::new("p1-ready-gemini");
    std::fs::write(
        hub.project.join("GEMINI.md"),
        "```agent-tools\ncoordinationhub: tools core, locks\n```\n",
    )
    .unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_coordinationhub"));
    cmd.args(["ready", "--json", "--storage-dir"])
        .arg(&hub.store)
        .arg("--project-root")
        .arg(&hub.project)
        .current_dir(&hub.project)
        .env_remove("COORDINATIONHUB_TOOLS")
        .env_remove("COORDINATIONHUB_PROJECT_ROOT")
        .env("COORDINATIONHUB_DISABLE", "seals")
        .env("COORDINATIONHUB_HOUSEKEEPING", "0");
    let out = cmd.output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let got = json::parse(&String::from_utf8_lossy(&out.stdout)).unwrap();
    let seals = got
        .get("tools")
        .and_then(|t| t.get("groups_off"))
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .find(|row| row.get("group").and_then(Value::as_str) == Some("seals"))
        .unwrap();
    let enable = seals.get("enable").and_then(Value::as_str).unwrap();
    assert!(
        enable.contains("GEMINI.md") && enable.contains("COORDINATIONHUB_DISABLE"),
        "expected both GEMINI.md and COORDINATIONHUB_DISABLE hints: {enable}"
    );
}

// ---------------------------------------------------------------------------
// Pass 2 adversarial review regression tests
// ---------------------------------------------------------------------------

// P2-1: Non-ASCII UTF-8 paths never panic in plain_path / gate / acquire_lock,
// and lowercase \\?\unc\ normalizes to \\server\share on Windows.
#[test]
fn non_ascii_paths_never_panic_and_windows_lowercase_unc_normalizes() {
    let hub = Hub::new("p2-utf8");
    let mut engine = open(&hub);
    reg(&mut engine, "w1", None);
    let locked = call(
        &mut engine,
        "acquire_lock",
        obj(vec![
            ("document_path", json::s("src/日本語.rs")),
            ("agent_id", json::s("w1")),
        ]),
    );
    assert_eq!(locked.get("acquired"), Some(&Value::Bool(true)));
    let gate = hub.run(&["gate", "src/日本語.rs", "--agent-id", "w2", "--json"]);
    assert_eq!(
        gate.code, 1,
        "stdout={} stderr={}",
        gate.stdout, gate.stderr
    );

    #[cfg(windows)]
    {
        let p = coordinationhub::util::plain_path(r"\\?\unc\srv\share\a.rs");
        assert_eq!(p, r"\\srv\share\a.rs");
    }
}

// P2-2: Leading/trailing `?` does not cause false positives or CPU blowup in validate_wave.
#[test]
fn validate_wave_question_mark_affixes_are_exact_and_fast() {
    let hub = Hub::new("p2-qmark");
    let mut engine = open(&hub);
    let make = |tag: &str| -> Value {
        let base = format!("?{}", "a*".repeat(180));
        json::arr(
            (0..50)
                .map(|i| json::s(format!("{base}{tag}{i}?")))
                .collect(),
        )
    };
    let start = std::time::Instant::now();
    let reply = call(
        &mut engine,
        "validate_wave",
        obj(vec![(
            "agents",
            json::arr(vec![
                obj(vec![("agent_id", json::s("a")), ("scope", make("x"))]),
                obj(vec![("agent_id", json::s("b")), ("scope", make("y"))]),
            ]),
        )]),
    );
    assert_eq!(reply.get("valid"), Some(&Value::Bool(true)), "{reply:?}");
    assert!(start.elapsed().as_secs() < 2, "took {:?}", start.elapsed());
}

// P2-3: Reparenting propagates recorded_depth to descendants and blocks reaped depth-3 revival.
#[test]
fn depth_cap_propagates_on_reparent_and_blocks_reaped_revival() {
    let hub = Hub::new("p2-depth-reparent");
    let mut engine = open(&hub);
    reg(&mut engine, "r0", None);
    reg(&mut engine, "d0", None);
    reg(&mut engine, "d1", Some("d0"));

    // Reparent d0 under r0: d1 is now at depth 2 (r0 -> d0 -> d1).
    reg(&mut engine, "d0", Some("r0"));
    // Deregister d0: d1's propagated recorded_depth (2) still prevents spawning d2.
    call(
        &mut engine,
        "deregister_agent",
        obj(vec![("agent_id", json::s("d0"))]),
    );
    let err = engine
        .call(
            "register_agent",
            &obj(vec![
                ("agent_id", json::s("d2")),
                ("parent_id", json::s("d1")),
            ]),
        )
        .unwrap_err();
    assert!(err.contains("max_coordinator_depth"), "{err}");

    // Reaped d2 under d0->d1->d2 blocks reparenting d0 under r0.
    let hub2 = Hub::new("p2-depth-reap");
    let mut e2 = open(&hub2);
    reg(&mut e2, "r0", None);
    reg(&mut e2, "d0", None);
    reg(&mut e2, "d1", Some("d0"));
    reg(&mut e2, "d2", Some("d1"));
    e2.store.begin().unwrap();
    e2.store.state.agent_mut("d2").unwrap().status = "stopped".into();
    e2.store
        .state
        .record_event("agent.reaped", obj(vec![("agent_id", json::s("d2"))]));
    e2.store.commit().unwrap();
    e2.store.end();

    let err = e2
        .call(
            "register_agent",
            &obj(vec![
                ("agent_id", json::s("d0")),
                ("parent_id", json::s("r0")),
            ]),
        )
        .unwrap_err();
    assert!(err.contains("max_coordinator_depth"), "{err}");
}
