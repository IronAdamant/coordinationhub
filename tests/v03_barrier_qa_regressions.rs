//! Pass #1 Adversarial QA regressions for CoordinationHub (`CH1`, `CH2`, `CH5`, `CH6`, `CH8`).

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
        "chub-v03bqa-{tag}-{}-{}",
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
fn pass1_qa_regressions_ch1_ch2_ch5_ch6_ch8() {
    let dir = temp_git_repo("qa-ch12568");
    let store = dir.join(".coordinationhub");
    let mut e = Engine::open(Some(&store), Some(&dir), "hub").unwrap();
    let head0 = git_head(&dir);

    // CH2: mark_verified must refuse ghost/unopened waves.
    let ghost_err = e
        .call(
            "wave_barrier",
            &obj(vec![
                ("action", json::s("mark_verified")),
                ("wave_id", json::s("W-GHOST")),
            ]),
        )
        .unwrap_err();
    assert!(ghost_err.contains("unknown wave"), "{ghost_err}");

    // CH1: commit_pause must refuse ghost waves, refuse overwriting active commit_pause,
    //      and capture live HEAD as expected_head when omitted.
    let pause_ghost = e
        .call(
            "wave_barrier",
            &obj(vec![
                ("action", json::s("commit_pause")),
                ("wave_id", json::s("W-GHOST")),
            ]),
        )
        .unwrap_err();
    assert!(pause_ghost.contains("unknown wave"), "{pause_ghost}");

    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("W1")),
            ("agents", json::arr(vec![json::s("a1")])),
            ("write_set", json::arr(vec![json::s("src/w1.rs")])),
        ]),
    );
    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("W2")),
            ("agents", json::arr(vec![json::s("a2")])),
            ("write_set", json::arr(vec![json::s("src/w2.rs")])),
        ]),
    );
    // Engage commit_pause on W1 omitting expected_head -> must capture live HEAD (head0).
    let paused = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("commit_pause")),
            ("wave_id", json::s("W1")),
        ]),
    );
    assert_eq!(
        paused
            .get("commit_pause")
            .and_then(|p| p.get("expected_head"))
            .and_then(Value::as_str),
        Some(head0.as_str())
    );
    // Hijack attempt: commit_pause on W2 or W1 while W1 pause is active -> refused!
    let hijack_w2 = e
        .call(
            "wave_barrier",
            &obj(vec![
                ("action", json::s("commit_pause")),
                ("wave_id", json::s("W2")),
            ]),
        )
        .unwrap_err();
    assert!(hijack_w2.contains("already active"), "{hijack_w2}");
    let hijack_w1 = e
        .call(
            "wave_barrier",
            &obj(vec![
                ("action", json::s("commit_pause")),
                ("wave_id", json::s("W1")),
            ]),
        )
        .unwrap_err();
    assert!(hijack_w1.contains("already active"), "{hijack_w1}");
    // Attempting advance_head with unchanged head0 must fail because live HEAD was captured!
    let same_head_err = e
        .call(
            "wave_barrier",
            &obj(vec![
                ("action", json::s("advance_head")),
                ("wave_id", json::s("W1")),
                ("commit_sha", json::s(&head0)),
            ]),
        )
        .unwrap_err();
    assert!(
        same_head_err.contains("HEAD has not advanced"),
        "{same_head_err}"
    );
    // CH2: mark_verified on W2 while commit_pause is active must also fail!
    let mv_paused = e
        .call(
            "wave_barrier",
            &obj(vec![
                ("action", json::s("mark_verified")),
                ("wave_id", json::s("W2")),
            ]),
        )
        .unwrap_err();
    assert!(mv_paused.contains("commit_pause is active"), "{mv_paused}");

    // Advance HEAD & close W1, then verify CH2: open(wave_id="W1") on WAVE_CLOSED or WAVE_VERIFIED is refused!
    let head1 = git_commit_file(&dir, "src/w1.rs", "pub fn w1() {}\n", "w1 keep");
    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("advance_head")),
            ("wave_id", json::s("W1")),
            ("commit_sha", json::s(&head1)),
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
    let reopen_closed = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("W1")),
            ("agents", json::arr(vec![json::s("evil")])),
            ("write_set", json::arr(vec![json::s("src/evil.rs")])),
        ]),
    );
    assert_eq!(reopen_closed.get("opened"), Some(&json::b(false)));
    assert_eq!(str_field(&reopen_closed, "error"), "wave_already_exists");

    ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("mark_verified")),
            ("wave_id", json::s("W2")),
        ]),
    );
    let reopen_verified = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("W2")),
        ]),
    );
    assert_eq!(reopen_verified.get("opened"), Some(&json::b(false)));
    assert_eq!(str_field(&reopen_verified, "error"), "wave_already_exists");

    // CH5: Windows drive-relative / root-relative path escape rejected when project_root is None.
    assert!(
        coordinationhub::root_guard::confine_repo_path(None, r"\Users\miko5\outside_secret.md")
            .is_err(),
        "CH5: root-relative backslash path must be rejected when project_root is None"
    );
    assert!(
        coordinationhub::root_guard::confine_repo_path(None, "/etc/passwd").is_err(),
        "CH5: root-relative slash path must be rejected when project_root is None"
    );

    // CH6: --project-root=, CWD=$HOME/C:\, plan/seals refusal, and wave-barrier --allow-home-root.
    let bin = env!("CARGO_BIN_EXE_coordinationhub");
    let home = util::home_dir();
    let fs_root = if cfg!(windows) { r"C:\" } else { "/" };
    let eq_root = Command::new(bin)
        .args(["ready", "--json", &format!("--project-root={fs_root}")])
        .output()
        .unwrap();
    assert_eq!(eq_root.status.code(), Some(1));
    let eq_home = Command::new(bin)
        .args([
            "ready",
            "--json",
            &format!("--project-root={}", home.display()),
        ])
        .output()
        .unwrap();
    assert_eq!(eq_home.status.code(), Some(1));
    let cwd_home = Command::new(bin)
        .args(["ready", "--json"])
        .current_dir(&home)
        .output()
        .unwrap();
    assert_eq!(cwd_home.status.code(), Some(1));
    let cwd_root = Command::new(bin)
        .args(["ready", "--json"])
        .current_dir(fs_root)
        .output()
        .unwrap();
    assert_eq!(cwd_root.status.code(), Some(1));
    let plan_root = Command::new(bin)
        .args(["plan", "--project-root", fs_root])
        .output()
        .unwrap();
    assert_eq!(plan_root.status.code(), Some(2));
    let seals_home = Command::new(bin)
        .args(["seals", "--project-root"])
        .arg(&home)
        .output()
        .unwrap();
    assert_eq!(seals_home.status.code(), Some(2));
    let wb_allow = Command::new(bin)
        .args([
            "wave-barrier",
            "--action",
            "status",
            "--project-root",
            &home.display().to_string(),
            "--storage-dir",
            &store.display().to_string(),
            "--allow-home-root",
        ])
        .output()
        .unwrap();
    assert_eq!(
        wb_allow.status.code(),
        Some(0),
        "CH6: wave-barrier --allow-home-root failed: {}",
        String::from_utf8_lossy(&wb_allow.stderr)
    );

    // CH8 + CH-P2-3: Oversized Content-Length frame must NOT stall stdin AND
    // must close the desynchronized stream instead of executing smuggled body bytes.
    let mut child = Command::new(bin)
        .args([
            "serve-mcp",
            "--storage-dir",
            &store.display().to_string(),
            "--project-root",
            &dir.display().to_string(),
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().unwrap();
        stdin
            .write_all(b"Content-Length: 9999999999999\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"ping\"}\n")
            .unwrap();
        stdin.flush().unwrap();
    }
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("-32600")
            && !stdout.contains(r#""id":10"#)
            && !stdout.contains(r#""id": 10"#),
        "CH8/CH-P2-3: oversized Content-Length must return -32600 and close stream without executing smuggled body: {stdout}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
