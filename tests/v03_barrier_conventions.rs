//! End-to-end tests for Idea 1.12 (2-Phase Atomic Stage 4 KEEP Curation Barrier
//! & repo-wide commit-pause lock) and the 4 Shared Standalone Conventions.

mod common;

use common::Hub;
use coordinationhub::json::{self, Value};
use coordinationhub::{util, Engine};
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
        "chub-v03bc-{tag}-{}-{}",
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

fn git_head(dir: &Path) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_string()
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
    git_head(dir)
}

#[test]
fn idea_1_12_two_phase_keep_barrier_and_commit_pause_lock() {
    let dir = temp_git_repo("barrier");
    let store = dir.join(".coordinationhub");
    let mut e = Engine::open(Some(&store), Some(&dir), "hub").unwrap();
    let head0 = git_head(&dir);

    ok(
        &mut e,
        "register_agent",
        obj(vec![("agent_id", json::s("w1"))]),
    );
    ok(
        &mut e,
        "register_agent",
        obj(vec![("agent_id", json::s("w2"))]),
    );
    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("wave-1")),
            ("agents", json::arr(vec![json::s("w1")])),
            ("write_set", json::arr(vec![json::s("src/a.rs")])),
        ]),
    );
    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("mark_verified")),
            ("wave_id", json::s("wave-1")),
        ]),
    );

    let blocked_wave = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("wave-2")),
            ("agents", json::arr(vec![json::s("w2")])),
            ("write_set", json::arr(vec![json::s("src/b.rs")])),
        ]),
    );
    assert_eq!(blocked_wave.get("opened"), Some(&json::b(false)));
    assert_eq!(
        str_field(&blocked_wave, "error"),
        "wave_uncommitted_barrier"
    );
    let blocked_lock = ok(
        &mut e,
        "acquire_lock",
        obj(vec![
            ("document_path", json::s("src/b.rs")),
            ("agent_id", json::s("w2")),
        ]),
    );
    assert_eq!(blocked_lock.get("acquired"), Some(&json::b(false)));
    assert_eq!(
        str_field(&blocked_lock, "error"),
        "wave_uncommitted_barrier"
    );

    let paused = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("commit_pause")),
            ("wave_id", json::s("wave-1")),
            ("expected_head", json::s(&head0)),
            ("commit_msg_file", json::s(".git/COMMIT_EDITMSG")),
            ("reason", json::s("gpg signing timed out")),
        ]),
    );
    assert_eq!(paused.get("paused"), Some(&json::b(true)));
    let paused_lock = ok(
        &mut e,
        "acquire_lock",
        obj(vec![
            ("document_path", json::s("src/a.rs")),
            ("agent_id", json::s("w1")),
        ]),
    );
    assert_eq!(paused_lock.get("acquired"), Some(&json::b(false)));
    assert_eq!(str_field(&paused_lock, "error"), "commit_pause_active");

    // Finding #1: check_scope_expansion(apply: true) must refuse while commit_pause is active.
    let paused_expand = ok(
        &mut e,
        "check_scope_expansion",
        obj(vec![
            ("wave_id", json::s("wave-1")),
            ("paths", json::arr(vec![json::s("src/new.rs")])),
            ("apply", json::b(true)),
        ]),
    );
    assert_eq!(paused_expand.get("applied"), Some(&json::b(false)));
    assert_eq!(str_field(&paused_expand, "error"), "commit_pause_active");

    // Finding #2a: verify_git_head: false is removed from MCP schema and cannot bypass live git HEAD verification.
    assert!(
        !include_str!("../assets/tools.json").contains("verify_git_head"),
        "MCP tool schema must not expose verify_git_head bypass"
    );
    let fake_sha = "0".repeat(40);
    let bypass_err = e
        .call(
            "wave_barrier",
            &obj(vec![
                ("action", json::s("advance_head")),
                ("wave_id", json::s("wave-1")),
                ("commit_sha", json::s(&fake_sha)),
                ("verify_git_head", json::b(false)),
            ]),
        )
        .unwrap_err();
    assert!(
        bypass_err.contains("does not match commit_sha"),
        "{bypass_err}"
    );

    // Finding #1: seam_handoff_path outside project_root must be rejected.
    let escape_handoff =
        coordinationhub::seam_waves::verify_seam_handoff("../outside_secret.md", Some(&dir), false);
    assert!(
        escape_handoff
            .iter()
            .any(|v| v.get("kind").and_then(Value::as_str) == Some("seam_handoff_outside_root")),
        "{escape_handoff:?}"
    );

    let stale_err = e
        .call(
            "wave_barrier",
            &obj(vec![
                ("action", json::s("advance_head")),
                ("wave_id", json::s("wave-1")),
                ("commit_sha", json::s(&head0)),
            ]),
        )
        .unwrap_err();
    assert!(stale_err.contains("HEAD has not advanced"), "{stale_err}");

    let head1 = git_commit_file(&dir, "src/a.rs", "pub fn a() -> i32 { 2 }\n", "wave-1 keep");
    let adv = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("advance_head")),
            ("wave_id", json::s("wave-1")),
            ("commit_sha", json::s(&head1)),
        ]),
    );
    assert_eq!(adv.get("advanced"), Some(&json::b(true)));
    assert_eq!(adv.get("commit_pause_cleared"), Some(&json::b(true)));

    let closed = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("close")),
            ("wave_id", json::s("wave-1")),
            ("commit_sha", json::s(&head1)),
        ]),
    );
    assert_eq!(closed.get("closed"), Some(&json::b(true)));

    let opened2 = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("wave-2")),
            ("agents", json::arr(vec![json::s("w2")])),
            ("write_set", json::arr(vec![json::s("src/b.rs")])),
        ]),
    );
    assert_eq!(opened2.get("opened"), Some(&json::b(true)));
    let lock2 = ok(
        &mut e,
        "acquire_lock",
        obj(vec![
            ("document_path", json::s("src/b.rs")),
            ("agent_id", json::s("w2")),
        ]),
    );
    assert_eq!(lock2.get("acquired"), Some(&json::b(true)));

    // Open a disjoint wave-other before wave-2 enters commit_pause so we can
    // verify cross-wave advance_head refusal without ghost-wave auto-creation.
    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("wave-other")),
            ("write_set", json::arr(vec![json::s("src/other.rs")])),
        ]),
    );
    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("mark_verified")),
            ("wave_id", json::s("wave-other")),
        ]),
    );
    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("commit_pause")),
            ("wave_id", json::s("wave-2")),
            ("reason", json::s("signing aborted")),
        ]),
    );
    // Regression: another wave must NOT clear or advance past wave-2's active commit_pause.
    let cross_err = e
        .call(
            "wave_barrier",
            &obj(vec![
                ("action", json::s("advance_head")),
                ("wave_id", json::s("wave-other")),
                ("commit_sha", json::s(&head1)),
            ]),
        )
        .unwrap_err();
    assert!(
        cross_err.contains("commit_pause is held by wave \"wave-2\""),
        "{cross_err}"
    );
    assert!(e
        .call(
            "wave_barrier",
            &obj(vec![("action", json::s("abort_pause"))])
        )
        .is_err());
    let aborted = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("abort_pause")),
            ("operator_confirmed", json::b(true)),
        ]),
    );
    assert_eq!(aborted.get("aborted"), Some(&json::b(true)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shared_standalone_conventions_home_refusal_compact_and_5state_health() {
    let repo_a = temp_git_repo("conv-a");
    let repo_b = temp_git_repo("conv-b");
    let home = util::home_dir();

    let home_err = Engine::open(None, Some(&home), "hub").err().unwrap();
    assert!(home_err.contains("refusing home directory"), "{home_err}");

    let mut e = Engine::open(None, Some(&repo_a), "hub").unwrap();
    let call_home_err = e
        .call(
            "status",
            &obj(vec![("project_root", json::s(home.display().to_string()))]),
        )
        .unwrap_err();
    assert!(
        call_home_err.contains("refusing home directory"),
        "{call_home_err}"
    );

    ok(
        &mut e,
        "register_agent",
        obj(vec![
            ("agent_id", json::s("only-in-b")),
            ("project_root", json::s(repo_b.display().to_string())),
        ]),
    );
    let in_a = ok(&mut e, "list_agents", obj(vec![]));
    assert_eq!(
        in_a.get("agents").and_then(Value::as_array).map(<[_]>::len),
        Some(0)
    );
    let in_b = ok(
        &mut e,
        "list_agents",
        obj(vec![(
            "project_root",
            json::s(repo_b.display().to_string()),
        )]),
    );
    assert_eq!(
        in_b.get("agents").and_then(Value::as_array).map(<[_]>::len),
        Some(1)
    );

    for i in 0..45 {
        ok(
            &mut e,
            "register_agent",
            obj(vec![(
                "agent_id",
                json::s(format!("worker-long-name-{i:03}")),
            )]),
        );
    }
    let compact = ok(&mut e, "list_agents", obj(vec![]));
    let compact_len = json::dumps_tight(&compact).len();
    assert!(compact_len <= 3072, "compact_len={compact_len}");
    assert!(compact.get("truncated_count").is_some());
    assert!(compact.get("verbose_hint").is_some());

    let verbose = ok(&mut e, "list_agents", obj(vec![("verbose", json::b(true))]));
    assert!(json::dumps_tight(&verbose).len() > 3072);
    assert_eq!(
        verbose
            .get("agents")
            .and_then(Value::as_array)
            .map(<[_]>::len),
        Some(45)
    );

    let hub = Hub::new("health-5state");
    let empty = hub.run(&["ready", "--json"]);
    assert_eq!(empty.code, 0);
    let ej = json::parse(empty.stdout.trim()).unwrap();
    assert_eq!(str_field(&ej, "health"), "READY_EMPTY");

    hub.run(&["register", "lead"]);
    let pop = hub.run(&["ready", "--json"]);
    assert_eq!(pop.code, 0);
    let pj = json::parse(pop.stdout.trim()).unwrap();
    assert_eq!(str_field(&pj, "health"), "READY");

    let bad_home = Command::new(env!("CARGO_BIN_EXE_coordinationhub"))
        .args(["ready", "--json", "--project-root"])
        .arg(&home)
        .output()
        .unwrap();
    assert_eq!(bad_home.status.code(), Some(1));
    let hj = json::parse(String::from_utf8_lossy(&bad_home.stdout).trim()).unwrap();
    assert_eq!(str_field(&hj, "health"), "ERROR");
    assert_eq!(hj.get("ready"), Some(&json::b(false)));

    let _ = std::fs::remove_dir_all(&repo_a);
    let _ = std::fs::remove_dir_all(&repo_b);
}
