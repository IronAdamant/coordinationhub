//! Pass #2 Adversarial QA regression tests (`CH-P2-1`..`CH-P2-9`) for `coordinationhub`.

use coordinationhub::json::{self, Value};
use coordinationhub::{util, Engine};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    json::obj(pairs)
}

fn ok(e: &mut Engine, tool: &str, args: Value) -> Value {
    e.call(tool, &args)
        .unwrap_or_else(|err| panic!("{tool} failed: {err}"))
}

fn field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("missing string {key} in {}", json::dumps(v)))
}

fn git_cmd(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@e",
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn temp_git_repo(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "chub-p2-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    git_cmd(&dir, &["init", "-q"]);
    std::fs::write(dir.join(".gitignore"), ".coordinationhub/\n").unwrap();
    std::fs::write(dir.join("src/lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    git_cmd(&dir, &["add", "."]);
    git_cmd(&dir, &["commit", "-q", "-m", "initial"]);
    dir
}

fn commit_file(dir: &Path, rel: &str, body: &str, msg: &str) -> String {
    let full = dir.join(rel);
    if let Some(p) = full.parent() {
        std::fs::create_dir_all(p).unwrap();
    }
    std::fs::write(&full, body).unwrap();
    git_cmd(dir, &["add", "--", rel]);
    git_cmd(dir, &["commit", "-q", "-m", msg]);
    git_cmd(dir, &["rev-parse", "HEAD"])
}

fn barrier(e: &mut Engine, action: &str, wave_id: &str, extra: Vec<(&str, Value)>) -> Value {
    let mut pairs = vec![("action", json::s(action)), ("wave_id", json::s(wave_id))];
    pairs.extend(extra);
    ok(e, "wave_barrier", obj(pairs))
}

fn barrier_err(e: &mut Engine, action: &str, wave_id: &str, extra: Vec<(&str, Value)>) -> String {
    let mut pairs = vec![("action", json::s(action)), ("wave_id", json::s(wave_id))];
    pairs.extend(extra);
    e.call("wave_barrier", &obj(pairs)).unwrap_err()
}

#[test]
fn ch_p2_1_prod_test_separation_normalization_broad_globs_and_scope_expansion() {
    let dir = temp_git_repo("ch-p2-1");
    let mut e = Engine::open(Some(&dir.join(".coordinationhub")), Some(&dir), "hub").unwrap();

    for bad in [
        "tests/../src/auth.rs",
        "docs/../src/auth.rs",
        "src/foo/tests/../auth.rs",
        "tests/../src/auth/**",
    ] {
        let v = ok(
            &mut e,
            "validate_wave",
            obj(vec![(
                "agents",
                json::arr(vec![obj(vec![
                    ("agent_id", json::s("tw")),
                    ("role", json::s("test_writer")),
                    ("scope", json::arr(vec![json::s(bad)])),
                ])]),
            )]),
        );
        assert_eq!(v.get("valid"), Some(&json::b(false)), "{bad}: {v:?}");
    }
    for broad in ["src/**", "crates/**"] {
        let v = ok(
            &mut e,
            "validate_wave",
            obj(vec![(
                "agents",
                json::arr(vec![obj(vec![
                    ("agent_id", json::s("pw")),
                    ("role", json::s("prod_writer")),
                    ("scope", json::arr(vec![json::s(broad)])),
                ])]),
            )]),
        );
        assert_eq!(v.get("valid"), Some(&json::b(false)), "{broad}: {v:?}");
    }

    ok(
        &mut e,
        "register_agent",
        obj(vec![("agent_id", json::s("tw-bypass"))]),
    );
    let upd = ok(
        &mut e,
        "update_agent_status",
        obj(vec![
            ("agent_id", json::s("tw-bypass")),
            ("scope", json::arr(vec![json::s("tests/../src/auth.rs")])),
        ]),
    );
    assert_eq!(upd.get("updated"), Some(&json::b(false)));

    barrier(
        &mut e,
        "open",
        "W-TW",
        vec![
            ("agents", json::arr(vec![json::s("tw-bypass")])),
            ("write_set", json::arr(vec![json::s("tests/auth_test.rs")])),
        ],
    );
    let expand = ok(
        &mut e,
        "check_scope_expansion",
        obj(vec![
            ("wave_id", json::s("W-TW")),
            ("agent_id", json::s("tw-bypass")),
            ("paths", json::arr(vec![json::s("src/auth.rs")])),
            ("apply", json::b(true)),
        ]),
    );
    assert_eq!(field(&expand, "status"), "blocked");
    assert_eq!(field(&expand, "error"), "prod_test_separation_violation");
    assert_eq!(expand.get("applied"), Some(&json::b(false)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ch_p2_2_wave_barrier_spoofed_expected_head_and_zero_commit_advance() {
    let dir = temp_git_repo("ch-p2-2");
    let mut e = Engine::open(Some(&dir.join(".coordinationhub")), Some(&dir), "hub").unwrap();
    let head0 = git_cmd(&dir, &["rev-parse", "HEAD"]);

    barrier(
        &mut e,
        "open",
        "W-STALE",
        vec![("write_set", json::arr(vec![json::s("src/a.rs")]))],
    );
    let spoof = barrier_err(
        &mut e,
        "commit_pause",
        "W-STALE",
        vec![("expected_head", json::s("0".repeat(40)))],
    );
    assert!(spoof.contains("does not match live git HEAD"), "{spoof}");

    barrier(&mut e, "mark_verified", "W-STALE", vec![]);
    let zero = barrier_err(
        &mut e,
        "advance_head",
        "W-STALE",
        vec![("commit_sha", json::s(&head0))],
    );
    assert!(zero.contains("HEAD has not advanced"), "{zero}");

    let head1 = commit_file(&dir, "src/a.rs", "pub fn a() {}\n", "w-stale commit");
    barrier(
        &mut e,
        "advance_head",
        "W-STALE",
        vec![("commit_sha", json::s(&head1))],
    );
    barrier(&mut e, "close", "W-STALE", vec![]);

    barrier(
        &mut e,
        "open",
        "W-NOCOMMIT",
        vec![
            ("upstream_wave_id", json::s("W-STALE")),
            ("write_set", json::arr(vec![json::s("src/b.rs")])),
        ],
    );
    barrier(&mut e, "mark_verified", "W-NOCOMMIT", vec![]);
    let seq_err = barrier_err(
        &mut e,
        "advance_head",
        "W-NOCOMMIT",
        vec![("commit_sha", json::s(&head1))],
    );
    assert!(seq_err.contains("HEAD has not advanced"), "{seq_err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ch_p2_3_mcp_framing_smuggling_duplicate_cl_and_non_object_json() {
    let dir = temp_git_repo("ch-p2-3");
    let store = dir.join(".coordinationhub");
    let bin = env!("CARGO_BIN_EXE_coordinationhub");
    let run_mcp = |payload: &[u8]| -> String {
        let mut child = Command::new(bin)
            .args([
                "serve-mcp",
                "--storage-dir",
                &store.display().to_string(),
                "--project-root",
                &dir.display().to_string(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            let stdin = child.stdin.as_mut().unwrap();
            stdin.write_all(payload).unwrap();
            stdin.flush().unwrap();
        }
        String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).into_owned()
    };

    let smuggle = run_mcp(
        b"Content-Length: 5000000\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"tools/call\",\"params\":{\"name\":\"status\",\"arguments\":{}}}\n",
    );
    assert!(
        smuggle.contains("-32600") && !smuggle.contains("99"),
        "{smuggle}"
    );

    let dup_cl = run_mcp(
        b"Content-Length: 5\r\nContent-Length: 39\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":88,\"method\":\"ping\"}\n",
    );
    assert!(
        dup_cl.contains("-32600") && !dup_cl.contains("88"),
        "{dup_cl}"
    );

    let non_obj = run_mcp(b"[1,2,3]\n42\n\"hello\"\nnull\n");
    assert_eq!(
        non_obj.lines().filter(|l| l.contains("-32600")).count(),
        4,
        "{non_obj}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ch_p2_4_file_confinement_and_windows_device_hang_guard() {
    let dir = temp_git_repo("ch-p2-4");
    let outside = std::env::temp_dir().join(format!("chub-p2-4-out-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(&outside).unwrap();
    let secret = outside.join("secret.txt");
    std::fs::write(&secret, "TOP_SECRET_DATA\n").unwrap();
    let evil_spec = outside.join("evil_spec.json");
    std::fs::write(&evil_spec, r#"{"agents":[]}"#).unwrap();

    let mut e = Engine::open(Some(&dir.join(".coordinationhub")), Some(&dir), "hub").unwrap();
    ok(
        &mut e,
        "register_agent",
        obj(vec![("agent_id", json::s("w1"))]),
    );

    let zero_stamp = format!("sha256-c1:{}", "0".repeat(64));
    let out_name = outside.file_name().unwrap().to_string_lossy().into_owned();
    for bad_ref in [
        format!("file:../{out_name}/secret.txt@{zero_stamp}"),
        format!("file:{}@{zero_stamp}", secret.display()),
        format!(r"file:\\?\CON@{zero_stamp}"),
        format!(r"file:\\.\CON@{zero_stamp}"),
        format!(r"file:\\.\NUL@{zero_stamp}"),
    ] {
        let err = e
            .call(
                "seal_put",
                &obj(vec![
                    ("agent_id", json::s("w1")),
                    (
                        "seals",
                        json::arr(vec![obj(vec![
                            ("ref", json::s("plan:t1")),
                            ("stamp", json::s(&zero_stamp)),
                            ("state", json::s("done")),
                            ("delivers", json::arr(vec![json::s(&bad_ref)])),
                        ])]),
                    ),
                ]),
            )
            .unwrap_err();
        assert!(!err.contains("ef518e0f"), "hash leaked: {err}");
    }

    let spec = ok(
        &mut e,
        "load_coordination_spec",
        obj(vec![("path", json::s(evil_spec.display().to_string()))]),
    );
    assert_eq!(spec.get("loaded"), Some(&json::b(false)));

    let vw = Command::new(env!("CARGO_BIN_EXE_coordinationhub"))
        .args(["validate-wave", "--spec", r"\\?\CON"])
        .output()
        .unwrap();
    assert_eq!(vw.status.code(), Some(2));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn ch_p2_5_open_wave_ratchet_active_locks_and_agent_hijack() {
    let dir = temp_git_repo("ch-p2-5");
    let mut e = Engine::open(Some(&dir.join(".coordinationhub")), Some(&dir), "hub").unwrap();
    for id in ["dead-worker", "lock-holder", "fresh-worker"] {
        ok(
            &mut e,
            "register_agent",
            obj(vec![("agent_id", json::s(id))]),
        );
    }
    ok(
        &mut e,
        "session_outcome",
        obj(vec![
            ("action", json::s("record")),
            ("agent_id", json::s("dead-worker")),
            ("outcome", json::s("failed_critic_p0")),
        ]),
    );
    let zombie = barrier(
        &mut e,
        "open",
        "W-ZOMBIE",
        vec![
            ("agents", json::arr(vec![json::s("dead-worker")])),
            ("write_set", json::arr(vec![json::s("src/z.rs")])),
        ],
    );
    assert_eq!(field(&zombie, "error"), "zero_reuse_ratchet");

    ok(
        &mut e,
        "acquire_lock",
        obj(vec![
            ("document_path", json::s("src/locked.rs")),
            ("agent_id", json::s("lock-holder")),
        ]),
    );
    let locked = barrier(
        &mut e,
        "open",
        "W-LOCKED",
        vec![
            ("agents", json::arr(vec![json::s("fresh-worker")])),
            ("write_set", json::arr(vec![json::s("src/locked.rs")])),
        ],
    );
    assert_eq!(field(&locked, "error"), "write_set_collision");

    let opened = barrier(
        &mut e,
        "open",
        "W-LEGIT",
        vec![
            ("agents", json::arr(vec![json::s("fresh-worker")])),
            ("write_set", json::arr(vec![json::s("src/legit.rs")])),
        ],
    );
    assert_eq!(opened.get("opened"), Some(&json::b(true)));
    let hijack = barrier(
        &mut e,
        "open",
        "W-LEGIT",
        vec![("agents", json::arr(vec![json::s("rogue-outsider")]))],
    );
    assert_eq!(field(&hijack, "error"), "wave_agents_conflict");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ch_p2_6_7_8_9_root_guard_junction_glob_env_panic_and_corrupt_store() {
    let dir = temp_git_repo("ch-p2-6789");
    let outside = std::env::temp_dir().join(format!("chub-p2-7-out-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "secret\n").unwrap();
    let bin = env!("CARGO_BIN_EXE_coordinationhub");

    // CH-P2-6: doctor and init refuse $HOME, filesystem root, and CONIN$.
    let fs_root = if cfg!(windows) { r"C:\" } else { "/" };
    for root_arg in [
        util::home_dir().display().to_string(),
        fs_root.into(),
        "CONIN$".into(),
    ] {
        let doc = Command::new(bin)
            .args(["doctor", "--json", "--project-root", &root_arg])
            .output()
            .unwrap();
        assert_eq!(
            doc.status.code(),
            Some(1),
            "doctor must refuse {root_arg:?}"
        );
    }
    let init_dev = Command::new(bin)
        .args(["init", "--project-root", "CONIN$"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(init_dev.status.code(), Some(1));
    assert!(!dir.join("CONIN$").exists());

    // CH-P2-7: Glob prefix confinement blocks in-repo junction/symlink escapes.
    let link = dir.join("link_out");
    #[cfg(windows)]
    let linked = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &link.display().to_string(),
            &outside.display().to_string(),
        ])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&outside, &link).is_ok();
    assert!(linked);

    let store = dir.join(".coordinationhub");
    let mut e = Engine::open(Some(&store), Some(&dir), "hub").unwrap();
    for glob in [
        "link_out*/*",
        "link_out*/secret.txt",
        "*out/secret.txt",
        "[l]ink_out/secret.txt",
        "link_out/**",
    ] {
        let chk = ok(
            &mut e,
            "check_scope_expansion",
            obj(vec![
                ("wave_id", json::s("W-JUNC")),
                ("paths", json::arr(vec![json::s(glob)])),
            ]),
        );
        assert_eq!(field(&chk, "status"), "protected", "{glob}");
    }

    // CH-P2-8: Extreme/non-finite COORDINATIONHUB_LOCK_WAIT_S never panics.
    for val in ["1e308", "inf", "NaN"] {
        let out = Command::new(bin)
            .args([
                "status",
                "--json",
                "--storage-dir",
                &store.display().to_string(),
                "--project-root",
                &dir.display().to_string(),
            ])
            .env("COORDINATIONHUB_LOCK_WAIT_S", val)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "LOCK_WAIT_S={val}");
    }

    // CH-P2-9: Total-store corruption fails closed without truncating journal.
    ok(
        &mut e,
        "register_agent",
        obj(vec![("agent_id", json::s("s1"))]),
    );
    drop(e);
    let journal = store.join("coordination.jsonl");
    for payload in [
        &b"TOTAL_CORRUPTION_BINARY_\xff\xfe_NO_NEWLINE"[..],
        &b"COMPLETELY_CORRUPTED_STORE_LINE\n"[..],
        &b"\nCOMPLETELY_CORRUPTED_AFTER_BLANK_LINE\n"[..],
        &b"   \n\t\nTOTAL_CORRUPTION_AFTER_SPACES_\xff\xfe"[..],
    ] {
        std::fs::write(&journal, payload).unwrap();
        let out = Command::new(bin)
            .args([
                "status",
                "--json",
                "--storage-dir",
                &store.display().to_string(),
                "--project-root",
                &dir.display().to_string(),
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(std::fs::read(&journal).unwrap(), payload);
    }
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&outside);
}
