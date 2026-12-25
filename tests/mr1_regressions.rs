//! Regression tests for Meta-Adversarial Review #1 (`MR1-19`) in `coordinationhub`.

use coordinationhub::json::{self, Value};
use coordinationhub::Engine;
use std::path::PathBuf;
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
        "chub-mr1-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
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

#[test]
fn mr1_19_check_scope_expansion_refuses_ghost_wave_on_apply() {
    let dir = temp_git_repo("ghost-apply");
    let store = dir.join(".coordinationhub");
    let mut e = Engine::open(Some(&store), Some(&dir), "hub").unwrap();

    // Dry-run (apply=false) remains allowed as a read-only pre-check.
    let dry = ok(
        &mut e,
        "check_scope_expansion",
        obj(vec![
            ("wave_id", json::s("W-GHOST")),
            ("paths", json::arr(vec![json::s("src/a.rs")])),
        ]),
    );
    assert_eq!(str_field(&dry, "status"), "free");
    assert_eq!(dry.get("applied"), Some(&json::b(false)));

    // apply=true on unknown/unopened wave MUST be refused with `wave_not_found`.
    let blocked = ok(
        &mut e,
        "check_scope_expansion",
        obj(vec![
            ("wave_id", json::s("W-GHOST")),
            ("paths", json::arr(vec![json::s("src/a.rs")])),
            ("apply", json::b(true)),
        ]),
    );
    assert_eq!(str_field(&blocked, "status"), "blocked");
    assert_eq!(str_field(&blocked, "error"), "wave_not_found");
    assert_eq!(blocked.get("applied"), Some(&json::b(false)));

    // Confirm zero ghost wave record was persisted.
    let status = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("status")),
            ("wave_id", json::s("W-GHOST")),
        ]),
    );
    assert_eq!(
        status
            .get("waves")
            .and_then(Value::as_array)
            .map(<[_]>::len),
        Some(0),
        "ghost wave must never be auto-created: {}",
        json::dumps(&status)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mr1_19_open_wave_enforces_confinement_and_protected_boundaries() {
    let dir = temp_git_repo("open-confinement");
    let store = dir.join(".coordinationhub");
    std::fs::create_dir_all(dir.join(".sigillum")).unwrap();
    std::fs::write(
        dir.join(".sigillum/spec-lock.manifest"),
        "# sigillum-spec-lock-v1\nsha256-c1:0000000000000000000000000000000000000000000000000000000000000000  specs/auth.spec.md\n",
    )
    .unwrap();
    let mut e = Engine::open(Some(&store), Some(&dir), "hub").unwrap();
    let outside_abs = std::env::temp_dir()
        .join("mr1-19-outside.rs")
        .display()
        .to_string();

    let bad_entries = [
        "../outside.txt",
        "../../outside.txt",
        "src/../../outside.txt",
        outside_abs.as_str(),
        ".git/config",
        ".git.",
        ".git ",
        ".git./config",
        ".git /HEAD",
        ".git:ads/config",
        ".git*",
        ".sigillum/spec-lock.manifest",
        ".sigillum.",
        ".sigillum ",
        ".sigillum./spec-lock.manifest",
        ".sigillum /allowlist.json",
        ".sigillum:ads/allowlist.json",
        ".sigillum*",
        "sub/.sigillum./manifest",
        "src/foo.rs.",
        "src/foo.rs ",
        "specs/auth.spec.md",
    ];

    for (idx, bad) in bad_entries.iter().enumerate() {
        let wave_id = format!("W-BAD-{idx}");
        let res = ok(
            &mut e,
            "wave_barrier",
            obj(vec![
                ("action", json::s("open")),
                ("wave_id", json::s(&wave_id)),
                ("write_set", json::arr(vec![json::s(*bad)])),
            ]),
        );
        assert_eq!(
            res.get("opened"),
            Some(&json::b(false)),
            "open_wave must reject {bad:?}: {}",
            json::dumps(&res)
        );
        assert_eq!(
            str_field(&res, "error"),
            "write_set_protected",
            "unexpected error for {bad:?}: {}",
            json::dumps(&res)
        );

        let chk = ok(
            &mut e,
            "check_scope_expansion",
            obj(vec![
                ("wave_id", json::s(&wave_id)),
                ("paths", json::arr(vec![json::s(*bad)])),
            ]),
        );
        assert_eq!(
            str_field(&chk, "status"),
            "protected",
            "check_scope_expansion must mark {bad:?} protected: {}",
            json::dumps(&chk)
        );
    }

    // Legitimate repo-confined source path still opens cleanly.
    let good = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("W-GOOD")),
            ("write_set", json::arr(vec![json::s("src/ok.rs")])),
        ]),
    );
    assert_eq!(good.get("opened"), Some(&json::b(true)));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mr1_19_open_wave_rejects_downward_reset_and_write_set_tampering() {
    let dir = temp_git_repo("reopen-guard");
    let store = dir.join(".coordinationhub");
    let mut e = Engine::open(Some(&store), Some(&dir), "hub").unwrap();

    // Open W1 at generation=1, surgical_round=2 with scope_fingerprint + write_set.
    let opened = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("W1")),
            ("agents", json::arr(vec![json::s("w1")])),
            ("write_set", json::arr(vec![json::s("src/a.rs")])),
            ("generation", json::i(1)),
            ("surgical_round", json::i(2)),
            ("scope_fingerprint", json::s("fp-w1")),
        ]),
    );
    assert_eq!(opened.get("opened"), Some(&json::b(true)));

    // Downward reset of surgical_round (2 -> 1 or default 0) on OPEN wave MUST fail.
    for sr in [0i64, 1i64] {
        let rej = ok(
            &mut e,
            "wave_barrier",
            obj(vec![
                ("action", json::s("open")),
                ("wave_id", json::s("W1")),
                ("generation", json::i(1)),
                ("surgical_round", json::i(sr)),
            ]),
        );
        assert_eq!(rej.get("opened"), Some(&json::b(false)));
        assert_eq!(str_field(&rej, "error"), "wave_reopen_regression");
    }

    // Conflicting write_set tampering (swap, shrink to empty, or unapproved expand) MUST fail.
    for tampered in [vec!["src/b.rs"], vec![], vec!["src/a.rs", "src/sneaky.rs"]] {
        let rej = ok(
            &mut e,
            "wave_barrier",
            obj(vec![
                ("action", json::s("open")),
                ("wave_id", json::s("W1")),
                ("generation", json::i(1)),
                ("surgical_round", json::i(2)),
                (
                    "write_set",
                    json::arr(tampered.into_iter().map(json::s).collect()),
                ),
            ]),
        );
        assert_eq!(rej.get("opened"), Some(&json::b(false)));
        assert_eq!(str_field(&rej, "error"), "wave_write_set_conflict");
    }

    // Legitimate forward escalation Gen 1 (round 2) -> Gen 2 (round 0) omitting write_set
    // succeeds AND preserves existing write_set.
    let gen2 = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("W1")),
            ("generation", json::i(2)),
            ("surgical_round", json::i(0)),
        ]),
    );
    assert_eq!(gen2.get("opened"), Some(&json::b(true)));
    let w1_ws = gen2
        .get("wave")
        .and_then(|w| w.get("write_set"))
        .and_then(Value::as_array)
        .unwrap();
    assert_eq!(w1_ws, &[json::s("src/a.rs")]);

    // Downward reset of generation (2 -> 1, explicit or defaulted) MUST fail!
    let reset_explicit = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("W1")),
            ("generation", json::i(1)),
            ("surgical_round", json::i(2)),
        ]),
    );
    assert_eq!(reset_explicit.get("opened"), Some(&json::b(false)));
    assert_eq!(
        str_field(&reset_explicit, "error"),
        "wave_reopen_regression"
    );

    let reset_default = ok(
        &mut e,
        "wave_barrier",
        obj(vec![
            ("action", json::s("open")),
            ("wave_id", json::s("W1")),
        ]),
    );
    assert_eq!(reset_default.get("opened"), Some(&json::b(false)));
    assert_eq!(str_field(&reset_default, "error"), "wave_reopen_regression");

    // Invalid generation/surgical_round bounds MUST fail (schema + handler defense in depth)!
    let neg_err = e
        .call(
            "wave_barrier",
            &obj(vec![
                ("action", json::s("open")),
                ("wave_id", json::s("W-NEG")),
                ("generation", json::i(0)),
                ("surgical_round", json::i(-1)),
            ]),
        )
        .unwrap_err();
    assert!(neg_err.contains("generation"), "{neg_err}");

    let _ = std::fs::remove_dir_all(&dir);
}
