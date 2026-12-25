//! Combined Suite #2 regression tests for `coordinationhub`:
//! - `C2-CB-1`: Oversized (`>1 MB`) newline and `Content-Length` MCP frames echo
//!   primitive top-level `"id"` in `-32600` (returning `null` for non-primitive `id`).
//! - `C2-CB-7`: Non-primitive JSON-RPC `id` (`{"obj":1}`, arrays, booleans) rejected
//!   with `-32600` + `"id": null`.
//! - `C2-E2E-1`: Pure-Rust Windows `core.autocrlf` lookup preserves clean CRLF checkouts
//!   while respecting local `.git/config` `core.autocrlf = false` and linked worktrees.

use coordinationhub::json::{self, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const HUB: &str = env!("CARGO_BIN_EXE_coordinationhub");

fn temp_dir(tag: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "chub-c2-{tag}-{}-{}-{n}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_repo(tag: &str) -> PathBuf {
    let dir = temp_dir(tag);
    fs::create_dir_all(dir.join("src")).unwrap();
    let out = coordinationhub::git_exec::git_command(&dir)
        .expect("git_command")
        .args(["init", "-q"])
        .output()
        .expect("git init");
    assert!(out.status.success(), "git init failed");
    dir
}

fn mcp_exchange(repo: &Path, store: &Path, chunks: &[&[u8]]) -> Vec<Value> {
    let mut child = Command::new(HUB)
        .args([
            "serve-mcp",
            "--storage-dir",
            &store.display().to_string(),
            "--project-root",
            &repo.display().to_string(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn coordinationhub serve-mcp");
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let owned: Vec<Vec<u8>> = chunks.iter().map(|c| c.to_vec()).collect();
    let writer = std::thread::spawn(move || {
        for chunk in owned {
            let _ = stdin.write_all(&chunk);
            let _ = stdin.flush();
        }
    });
    let mut replies = Vec::new();
    for line in BufReader::new(stdout).lines() {
        let line = line.expect("stdout line");
        if line.trim().is_empty() {
            continue;
        }
        replies.push(json::parse(&line).unwrap_or_else(|e| panic!("bad json ({e}): {line}")));
    }
    let _ = writer.join();
    let status = child.wait().expect("wait hub mcp");
    assert!(status.success(), "hub mcp exited non-zero: {status:?}");
    replies
}

fn err_code(v: &Value) -> Option<i64> {
    v.get("error")
        .and_then(|e| e.get("code"))
        .and_then(Value::as_i64)
}

#[test]
fn c2_cb1_and_cb7_oversized_id_recovery_and_non_primitive_id_rejection() {
    let dir = init_repo("cb1-cb7");
    let store = dir.join(".coordinationhub");
    let pad = "A".repeat(coordinationhub::mcp::MAX_FRAME + 2048);

    let big_int = format!(
        r#"{{"jsonrpc":"2.0","id":42,"method":"tools/call","params":{{"name":"status","arguments":{{"note":"{pad}"}}}}}}"#
    );
    let big_str = format!(
        r#"{{"jsonrpc":"2.0","id":"req-hub-9","method":"tools/call","params":{{"name":"status","arguments":{{"note":"{pad}"}}}}}}"#
    );
    let big_obj = format!(
        r#"{{"jsonrpc":"2.0","id":{{"obj":1}},"method":"tools/call","params":{{"name":"status","arguments":{{"note":"{pad}"}}}}}}"#
    );
    let cl_body = format!(
        r#"{{"jsonrpc":"2.0","id":77,"method":"tools/call","params":{{"name":"status","arguments":{{"note":"{pad}"}}}}}}"#
    );
    let cl_frame = format!("Content-Length: {}\r\n\r\n{cl_body}", cl_body.len());

    let bad_obj =
        "{\"jsonrpc\":\"2.0\",\"id\":{\"obj\":1},\"method\":\"tools/list\",\"params\":{}}\n";
    let bad_arr = "{\"jsonrpc\":\"2.0\",\"id\":[1,2],\"method\":\"tools/list\",\"params\":{}}\n";
    let bad_bool = "{\"jsonrpc\":\"2.0\",\"id\":true,\"method\":\"tools/list\",\"params\":{}}\n";
    let ping = "{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"ping\"}\n";

    let big_int_line = format!("{big_int}\n");
    let big_str_line = format!("{big_str}\n");
    let big_obj_line = format!("{big_obj}\n");

    let replies = mcp_exchange(
        &dir,
        &store,
        &[
            big_int_line.as_bytes(),
            big_str_line.as_bytes(),
            big_obj_line.as_bytes(),
            cl_frame.as_bytes(),
            bad_obj.as_bytes(),
            bad_arr.as_bytes(),
            bad_bool.as_bytes(),
            ping.as_bytes(),
        ],
    );
    assert_eq!(replies.len(), 8, "replies={replies:?}");

    assert_eq!(err_code(&replies[0]), Some(-32600));
    assert_eq!(replies[0].get("id"), Some(&Value::Int(42)));

    assert_eq!(err_code(&replies[1]), Some(-32600));
    assert_eq!(
        replies[1].get("id"),
        Some(&Value::String("req-hub-9".into()))
    );

    assert_eq!(err_code(&replies[2]), Some(-32600));
    assert_eq!(replies[2].get("id"), Some(&Value::Null));

    assert_eq!(err_code(&replies[3]), Some(-32600));
    assert_eq!(replies[3].get("id"), Some(&Value::Int(77)));

    for idx in [4usize, 5, 6] {
        assert_eq!(err_code(&replies[idx]), Some(-32600), "{:?}", replies[idx]);
        assert_eq!(
            replies[idx].get("id"),
            Some(&Value::Null),
            "{:?}",
            replies[idx]
        );
        assert!(replies[idx].get("result").is_none());
    }

    assert_eq!(replies[7].get("id"), Some(&Value::Int(9)));
    assert!(replies[7].get("result").is_some());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn c2_e2e1_git_command_preserves_windows_autocrlf_and_respects_local_override() {
    let dir = init_repo("e2e1");
    let git_out = |args: &[&str]| {
        let out = coordinationhub::git_exec::git_command(&dir)
            .expect("git_command")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    fs::write(dir.join("src/a.rs"), "pub fn a() {}\r\npub fn b() {}\r\n").unwrap();
    git_out(&["add", "-A"]);
    git_out(&["commit", "-q", "-m", "init"]);

    fs::remove_file(dir.join("src/a.rs")).unwrap();
    git_out(&["checkout", "--", "."]);
    let status = git_out(&["status", "--porcelain"]);
    assert!(
        status.trim().is_empty(),
        "clean checkout reported dirty under git_exec::git_command: {status:?}"
    );

    // Explicit local `.git/config` `core.autocrlf = false` must NOT be overridden.
    let mut cfg = fs::read_to_string(dir.join(".git/config")).unwrap();
    cfg.push_str("\n[core]\n\tautocrlf = false\n");
    fs::write(dir.join(".git/config"), cfg).unwrap();

    let cmd = coordinationhub::git_exec::git_command(&dir).expect("git_command");
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(
        !args.iter().any(|a| a.starts_with("core.autocrlf=")),
        "local core.autocrlf=false must suppress -c core.autocrlf=... override: {args:?}"
    );

    // Linked worktree inherits main's `.git/config` via `gitdir:` + `commondir`.
    let wt = temp_dir("e2e1-wt");
    let _ = fs::remove_dir_all(&wt);
    git_out(&["worktree", "add", "-q", &wt.display().to_string(), "HEAD"]);
    let wt_cmd = coordinationhub::git_exec::git_command(&wt).expect("wt git_command");
    let wt_args: Vec<String> = wt_cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(
        !wt_args.iter().any(|a| a.starts_with("core.autocrlf=")),
        "linked worktree must respect main .git/config core.autocrlf=false: {wt_args:?}"
    );

    let _ = coordinationhub::git_exec::git_command(&dir)
        .expect("git_command")
        .args(["worktree", "remove", "--force"])
        .arg(&wt)
        .status();
    let _ = fs::remove_dir_all(&wt);
    let _ = fs::remove_dir_all(&dir);
}
