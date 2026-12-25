//! End-to-end tests for Idea 1.10 (Zero-Reuse Failed-Agent Ratchet &
//! Generational Recovery) and Idea 1.11 (Closed-World Seam Waves,
//! `prod_writer != test_writer`, and atomic `check_scope_expansion`).

use coordinationhub::json::{self, Value};
use coordinationhub::{house, util, Engine};
use std::path::{Path, PathBuf};
use std::process::Command;

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    json::obj(pairs)
}

fn ok(engine: &mut Engine, tool: &str, args: Value) -> Value {
    engine
        .call(tool, &args)
        .unwrap_or_else(|err| panic!("{tool} failed: {err}"))
}

fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("missing string {key} in {}", json::dumps(v)))
}

fn temp_git_repo(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "chub-v03rs-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args([
                "-c",
                "user.name=tester",
                "-c",
                "user.email=tester@example.com",
                "-c",
                "core.autocrlf=false",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-q"]);
    std::fs::write(dir.join(".gitignore"), ".coordinationhub/\n").unwrap();
    std::fs::write(dir.join("src/lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "initial"]);
    dir
}

fn git_commit_file(dir: &Path, rel: &str, body: &str, msg: &str) -> String {
    let full = dir.join(rel);
    if let Some(p) = full.parent() {
        std::fs::create_dir_all(p).unwrap();
    }
    std::fs::write(&full, body).unwrap();
    for args in [&["add", "--", rel][..], &["commit", "-q", "-m", msg][..]] {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=tester",
                "-c",
                "user.email=tester@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let head = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&head.stdout).trim().to_string()
}

#[test]
fn idea_1_10_zero_reuse_ratchet_releases_locks_and_blocks_gen3() {
    let dir = temp_git_repo("ratchet");
    let store = dir.join(".coordinationhub");
    let mut e = Engine::open(Some(&store), Some(&dir), "hub").unwrap();

    ok(
        &mut e,
        "register_agent",
        obj(vec![("agent_id", json::s("w1"))]),
    );
    ok(
        &mut e,
        "acquire_lock",
        obj(vec![
            ("document_path", json::s("src/lib.rs")),
            ("agent_id", json::s("w1")),
            ("region_start", json::i(1)),
            ("region_end", json::i(10)),
        ]),
    );
    ok(
        &mut e,
        "acquire_lock",
        obj(vec![
            ("document_path", json::s("src/extra.rs")),
            ("agent_id", json::s("w1")),
        ]),
    );
    assert_eq!(
        ok(&mut e, "list_locks", obj(vec![])).get("count"),
        Some(&json::i(2))
    );

    let rec = ok(
        &mut e,
        "session_outcome",
        obj(vec![
            ("action", json::s("record")),
            ("agent_id", json::s("w1")),
            ("conversation_id", json::s("conv-w1-gen1")),
            ("wave_id", json::s("wave-arena")),
            ("generation", json::i(1)),
            ("surgical_round", json::i(0)),
            ("outcome", json::s("failed_critic_p0")),
            ("resumable", json::b(true)),
            ("scope_fingerprint", json::s("fp-arena")),
        ]),
    );
    assert_eq!(rec.get("resumable"), Some(&json::b(false)));
    assert_eq!(rec.get("locks_released"), Some(&json::i(2)));
    assert_eq!(
        ok(&mut e, "list_locks", obj(vec![])).get("count"),
        Some(&json::i(0))
    );

    for (k, v) in [("agent_id", "w1"), ("conversation_id", "conv-w1-gen1")] {
        let chk = ok(
            &mut e,
            "session_outcome",
            obj(vec![("action", json::s("check_resume")), (k, json::s(v))]),
        );
        assert_eq!(chk.get("allowed"), Some(&json::b(false)));
        assert_eq!(chk.get("resumable"), Some(&json::b(false)));
    }
    let reg = ok(
        &mut e,
        "register_agent",
        obj(vec![("agent_id", json::s("w1"))]),
    );
    assert_eq!(reg.get("registered"), Some(&json::b(false)));
    assert_eq!(str_field(&reg, "reason"), "zero_reuse_ratchet");
    let hb = ok(&mut e, "heartbeat", obj(vec![("agent_id", json::s("w1"))]));
    assert_eq!(hb.get("updated"), Some(&json::b(false)));
    assert_eq!(str_field(&hb, "reason"), "zero_reuse_ratchet");

    ok(
        &mut e,
        "session_outcome",
        obj(vec![
            ("agent_id", json::s("critic-hot")),
            ("outcome", json::s("succeeded")),
            ("wave_id", json::s("wave-arena")),
        ]),
    );
    let ok_resume = ok(
        &mut e,
        "session_outcome",
        obj(vec![
            ("action", json::s("check_resume")),
            ("agent_id", json::s("critic-hot")),
        ]),
    );
    assert_eq!(ok_resume.get("allowed"), Some(&json::b(true)));

    let sr2 = ok(
        &mut e,
        "session_outcome",
        obj(vec![
            ("action", json::s("check_generation")),
            ("wave_id", json::s("wave-arena")),
            ("generation", json::i(1)),
            ("surgical_round", json::i(2)),
        ]),
    );
    assert_eq!(sr2.get("allowed"), Some(&json::b(true)));
    let sr3 = ok(
        &mut e,
        "session_outcome",
        obj(vec![
            ("action", json::s("check_generation")),
            ("wave_id", json::s("wave-arena")),
            ("generation", json::i(1)),
            ("surgical_round", json::i(3)),
        ]),
    );
    assert_eq!(sr3.get("allowed"), Some(&json::b(false)));
    assert_eq!(str_field(&sr3, "reason"), "surgical_round_cap_exceeded");

    let stag = ok(
        &mut e,
        "session_outcome",
        obj(vec![
            ("action", json::s("check_generation")),
            ("wave_id", json::s("wave-arena")),
            ("generation", json::i(2)),
            ("surgical_round", json::i(0)),
            ("disk_state_advanced", json::b(true)),
            ("hypothesis_falsified", json::b(false)),
            ("next_move_structurally_different", json::b(true)),
        ]),
    );
    assert_eq!(stag.get("allowed"), Some(&json::b(false)));
    assert_eq!(str_field(&stag, "directive"), "SPLIT");

    let gen3 = ok(
        &mut e,
        "session_outcome",
        obj(vec![
            ("action", json::s("check_generation")),
            ("wave_id", json::s("wave-arena")),
            ("generation", json::i(3)),
            ("surgical_round", json::i(0)),
            ("scope_fingerprint", json::s("fp-arena")),
        ]),
    );
    assert_eq!(gen3.get("allowed"), Some(&json::b(false)));
    assert_eq!(str_field(&gen3, "directive"), "SPLIT");
    assert!(json::dumps(&gen3).contains("\"debugger\""));

    e.store.begin().unwrap();
    house::prune_before(&mut e.store.state, util::now() + 7200.0);
    e.store.compact().unwrap();
    e.store.end();
    drop(e);

    let mut reopened = Engine::open(Some(&store), Some(&dir), "hub").unwrap();
    let still_blocked = ok(
        &mut reopened,
        "session_outcome",
        obj(vec![
            ("action", json::s("check_resume")),
            ("agent_id", json::s("w1")),
        ]),
    );
    assert_eq!(still_blocked.get("allowed"), Some(&json::b(false)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn idea_1_11_closed_world_seams_prod_test_disjoint_and_scope_expansion() {
    let dir = temp_git_repo("seams");
    let store = dir.join(".coordinationhub");
    let mut e = Engine::open(Some(&store), Some(&dir), "hub").unwrap();

    let mixed = ok(
        &mut e,
        "validate_wave",
        obj(vec![(
            "agents",
            json::arr(vec![obj(vec![
                ("agent_id", json::s("w1")),
                (
                    "scope",
                    json::arr(vec![json::s("src/auth.rs"), json::s("tests/auth_test.rs")]),
                ),
            ])]),
        )]),
    );
    assert_eq!(mixed.get("valid"), Some(&json::b(false)));
    assert!(mixed.get("prod_test_violations").is_some());

    let bad_role = ok(
        &mut e,
        "validate_wave",
        obj(vec![(
            "agents",
            json::arr(vec![
                obj(vec![
                    ("agent_id", json::s("p1")),
                    ("role", json::s("prod_writer")),
                    ("scope", json::arr(vec![json::s("tests/unit.rs")])),
                ]),
                obj(vec![
                    ("agent_id", json::s("t1")),
                    ("role", json::s("test_writer")),
                    ("scope", json::arr(vec![json::s("src/core.rs")])),
                ]),
            ]),
        )]),
    );
    assert_eq!(bad_role.get("valid"), Some(&json::b(false)));
    assert_eq!(
        bad_role
            .get("prod_test_violations")
            .and_then(Value::as_array)
            .map(<[_]>::len),
        Some(2)
    );

    let clean_roles = ok(
        &mut e,
        "validate_wave",
        obj(vec![(
            "agents",
            json::arr(vec![
                obj(vec![
                    ("agent_id", json::s("p1")),
                    ("role", json::s("prod_writer")),
                    ("scope", json::arr(vec![json::s("src/core.rs")])),
                ]),
                obj(vec![
                    ("agent_id", json::s("t1")),
                    ("role", json::s("test_writer")),
                    ("scope", json::arr(vec![json::s("tests/core_test.rs")])),
                ]),
            ]),
        )]),
    );
    assert_eq!(clean_roles.get("valid"), Some(&json::b(true)));

    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("wave-1")),
            ("agents", json::arr(vec![json::s("u1")])),
            ("write_set", json::arr(vec![json::s("src/seam.rs")])),
        ]),
    );
    let handoff_rel = ".swarmwork/handoffs/arena.md";
    std::fs::create_dir_all(dir.join(".swarmwork/handoffs")).unwrap();
    std::fs::write(dir.join(handoff_rel), "# Seam\nNo line-span index\n").unwrap();
    let blocked_k = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("wave-2")),
            ("upstream_wave_id", json::s("wave-1")),
            ("seam_handoff_path", json::s(handoff_rel)),
            ("write_set", json::arr(vec![json::s("src/net.rs")])),
        ]),
    );
    assert_eq!(blocked_k.get("opened"), Some(&json::b(false)));
    assert_eq!(
        str_field(&blocked_k, "error"),
        "upstream_prerequisite_failed"
    );

    let valid_handoff = "# Seam Contract: Arena\n| Section | Line Span |\n| :--- | :--- |\n| Signatures | #L6-L7 |\n\n## Signatures\npub fn acquire() {}\n";
    let sha = git_commit_file(&dir, handoff_rel, valid_handoff, "freeze seam contract");
    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("mark_verified")),
            ("wave_id", json::s("wave-1")),
        ]),
    );
    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("advance_head")),
            ("wave_id", json::s("wave-1")),
            ("commit_sha", json::s(&sha)),
        ]),
    );
    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("close")),
            ("wave_id", json::s("wave-1")),
        ]),
    );

    let opened_k = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("wave-2")),
            ("upstream_wave_id", json::s("wave-1")),
            ("seam_handoff_path", json::s(handoff_rel)),
            ("agents", json::arr(vec![json::s("w2")])),
            ("write_set", json::arr(vec![json::s("src/net.rs")])),
        ]),
    );
    assert_eq!(opened_k.get("opened"), Some(&json::b(true)));

    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("wave-3")),
            ("agents", json::arr(vec![json::s("w3")])),
            ("write_set", json::arr(vec![json::s("src/cache/**")])),
        ]),
    );
    std::fs::create_dir_all(dir.join(".sigillum")).unwrap();
    std::fs::write(
        dir.join(".sigillum/spec-lock.manifest"),
        "# sigillum-spec-lock-v1\nsha256-c1:0000000000000000000000000000000000000000000000000000000000000000  specs/auth.spec.md\n",
    )
    .unwrap();

    let free = ok(
        &mut e,
        "check_scope_expansion",
        obj(vec![
            ("wave_id", json::s("wave-2")),
            ("paths", json::arr(vec![json::s("src/util.rs")])),
            ("apply", json::b(true)),
        ]),
    );
    assert_eq!(str_field(&free, "status"), "free");
    assert_eq!(free.get("applied"), Some(&json::b(true)));

    let colliding = ok(
        &mut e,
        "check_scope_expansion",
        obj(vec![
            ("wave_id", json::s("wave-2")),
            ("paths", json::arr(vec![json::s("src/cache/lru.rs")])),
        ]),
    );
    assert_eq!(str_field(&colliding, "status"), "colliding");
    assert_eq!(str_field(&colliding, "owner_wave"), "wave-3");

    let protected = ok(
        &mut e,
        "check_scope_expansion",
        obj(vec![
            ("wave_id", json::s("wave-2")),
            ("paths", json::arr(vec![json::s("specs/auth.spec.md")])),
        ]),
    );
    assert_eq!(str_field(&protected, "status"), "protected");
    let _ = std::fs::remove_dir_all(&dir);
}
