//! Pass #1 Adversarial QA regressions for CoordinationHub (`CH3`, `CH4`, `CH7`).

use coordinationhub::json::{self, Value};
use coordinationhub::Engine;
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
        "chub-v03rqa-{tag}-{}-{}",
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
fn pass1_qa_regressions_ch3_ch4_ch7() {
    let dir = temp_git_repo("qa-ch347");
    let store = dir.join(".coordinationhub");
    let mut e = Engine::open(Some(&store), Some(&dir), "hub").unwrap();
    let bin = env!("CARGO_BIN_EXE_coordinationhub");

    // CH3: Irreversible Zero-Reuse Ratchet across outcome flip, acquire_lock, gate, and CLI heartbeat.
    ok(
        &mut e,
        "register_agent",
        obj(vec![("agent_id", json::s("worker-fail"))]),
    );
    let fail_rec = ok(
        &mut e,
        "session_outcome",
        obj(vec![
            ("action", json::s("record")),
            ("agent_id", json::s("worker-fail")),
            ("outcome", json::s("failed_critic_p0")),
        ]),
    );
    assert_eq!(fail_rec.get("resumable"), Some(&json::b(false)));

    // (a) Flipping failed session back to succeeded must be refused!
    let flip_err = e
        .call(
            "session_outcome",
            &obj(vec![
                ("action", json::s("record")),
                ("agent_id", json::s("worker-fail")),
                ("outcome", json::s("succeeded")),
            ]),
        )
        .unwrap_err();
    assert!(flip_err.contains("permanently locked out"), "{flip_err}");
    let chk = ok(
        &mut e,
        "session_outcome",
        obj(vec![
            ("action", json::s("check_resume")),
            ("agent_id", json::s("worker-fail")),
        ]),
    );
    assert_eq!(chk.get("allowed"), Some(&json::b(false)));

    // (b) Direct acquire_lock and gate must refuse locked-out failed agent!
    let lk = ok(
        &mut e,
        "acquire_lock",
        obj(vec![
            ("document_path", json::s("src/bypass.rs")),
            ("agent_id", json::s("worker-fail")),
        ]),
    );
    assert_eq!(lk.get("acquired"), Some(&json::b(false)));
    assert_eq!(str_field(&lk, "error"), "zero_reuse_ratchet");

    let gate_out = Command::new(bin)
        .args([
            "gate",
            "src/bypass.rs",
            "--agent-id",
            "worker-fail",
            "--json",
            "--storage-dir",
            &store.display().to_string(),
            "--project-root",
            &dir.display().to_string(),
        ])
        .output()
        .unwrap();
    assert_eq!(gate_out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&gate_out.stdout).contains("zero_reuse_ratchet"),
        "{}",
        String::from_utf8_lossy(&gate_out.stdout)
    );

    // (c) CLI heartbeat for failed agent must fail non-zero and never print "registered"!
    let hb_out = Command::new(bin)
        .args([
            "heartbeat",
            "worker-fail",
            "--storage-dir",
            &store.display().to_string(),
            "--project-root",
            &dir.display().to_string(),
        ])
        .output()
        .unwrap();
    assert_ne!(
        hb_out.status.code(),
        Some(0),
        "CH3: CLI heartbeat for failed agent must fail non-zero: stdout={} stderr={}",
        String::from_utf8_lossy(&hb_out.stdout),
        String::from_utf8_lossy(&hb_out.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&hb_out.stdout).contains("registered"),
        "CH3: CLI heartbeat must not print registered for failed agent: {}",
        String::from_utf8_lossy(&hb_out.stdout)
    );

    // CH4: check_scope_expansion confinement, .git/.sigillum glob protection, WAVE_VERIFIED barrier, WAVE_CLOSED immutability.
    let outside_md = std::env::temp_dir().join("ch4-outside.md");
    for bad in [
        "../../outside.txt",
        &outside_md.display().to_string(),
        "/.git/config",
        ".git*",
        ".sigillum*",
    ] {
        let rep = ok(
            &mut e,
            "check_scope_expansion",
            obj(vec![
                ("wave_id", json::s("W-SCOPE")),
                ("paths", json::arr(vec![json::s(bad)])),
            ]),
        );
        assert_eq!(
            str_field(&rep, "status"),
            "protected",
            "CH4: {bad:?} must be protected, got {}",
            json::dumps(&rep)
        );
    }

    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("W1")),
            ("write_set", json::arr(vec![json::s("src/w1.rs")])),
        ]),
    );
    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("W2")),
            ("write_set", json::arr(vec![json::s("src/w2.rs")])),
        ]),
    );
    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("mark_verified")),
            ("wave_id", json::s("W1")),
        ]),
    );
    // W1 is WAVE_VERIFIED -> W2 scope expansion with apply=true must be blocked!
    let blocked_apply = ok(
        &mut e,
        "check_scope_expansion",
        obj(vec![
            ("wave_id", json::s("W2")),
            ("paths", json::arr(vec![json::s("src/w2_extra.rs")])),
            ("apply", json::b(true)),
        ]),
    );
    assert_eq!(blocked_apply.get("applied"), Some(&json::b(false)));
    assert_eq!(
        str_field(&blocked_apply, "error"),
        "wave_uncommitted_barrier"
    );

    // Close W1, then check_scope_expansion(wave_id="W1", apply=true) must NOT mutate WAVE_CLOSED wave!
    let sha1 = git_commit_file(&dir, "src/w1.rs", "pub fn w1() {}\n", "close w1");
    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("advance_head")),
            ("wave_id", json::s("W1")),
            ("commit_sha", json::s(&sha1)),
        ]),
    );
    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("close")),
            ("wave_id", json::s("W1")),
        ]),
    );
    let closed_mutate = ok(
        &mut e,
        "check_scope_expansion",
        obj(vec![
            ("wave_id", json::s("W1")),
            ("paths", json::arr(vec![json::s("src/after_close.rs")])),
            ("apply", json::b(true)),
        ]),
    );
    assert_eq!(closed_mutate.get("applied"), Some(&json::b(false)));
    assert_eq!(str_field(&closed_mutate, "error"), "wave_not_open");

    // CH7: validate_wave prod_writer != test_writer catches `**` wildcard and Rust `*_tests.rs`.
    let star_prod = ok(
        &mut e,
        "validate_wave",
        obj(vec![(
            "agents",
            json::arr(vec![obj(vec![
                ("agent_id", json::s("p1")),
                ("role", json::s("prod_writer")),
                ("scope", json::arr(vec![json::s("**")])),
            ])]),
        )]),
    );
    assert_eq!(star_prod.get("valid"), Some(&json::b(false)));
    let plural_tests = ok(
        &mut e,
        "validate_wave",
        obj(vec![(
            "agents",
            json::arr(vec![obj(vec![
                ("agent_id", json::s("p2")),
                ("role", json::s("prod_writer")),
                ("scope", json::arr(vec![json::s("src/store_tests.rs")])),
            ])]),
        )]),
    );
    assert_eq!(plural_tests.get("valid"), Some(&json::b(false)));

    let _ = std::fs::remove_dir_all(&dir);
}
