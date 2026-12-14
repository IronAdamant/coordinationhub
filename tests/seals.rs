//! 1.5.0: the `seals` group (seal_put, seal_check, seal_ls, plan_set,
//! plan_supersede, plan_get), the plan gate in acquire_lock and the write
//! hook, `coordinationhub gate`, and the embedded Sigillum core in the hook.

mod common;

use common::Hub;
use coordinationhub::json::{self, Value};
use coordinationhub::sigillum_core::{hash, Scheme};
use coordinationhub::{hooks, Engine};
use std::path::PathBuf;

fn engine(name: &str) -> (Engine, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "chub-seal-{name}-{}-{}",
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
        Err(err) => err,
    }
}

fn c1(text: &str) -> String {
    hash(text.as_bytes(), Scheme::C1).unwrap().to_string()
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no {key} in {}", json::dumps(value)))
}

fn register(engine: &mut Engine, id: &str, parent: Option<&str>) {
    let mut pairs = vec![("agent_id", json::s(id))];
    if let Some(parent) = parent {
        pairs.push(("parent_id", json::s(parent)));
    }
    ok(engine, "register_agent", obj(pairs));
}

/// lead (root) > w1 > w1a, and lead > w2.
fn team(engine: &mut Engine) {
    register(engine, "lead", None);
    register(engine, "w1", Some("lead"));
    register(engine, "w2", Some("lead"));
    register(engine, "w1a", Some("w1"));
}

fn put(agent: &str, items: Vec<Value>) -> Value {
    obj(vec![
        ("agent_id", json::s(agent)),
        ("items", json::arr(items)),
    ])
}

fn item(pairs: Vec<(&str, &str)>) -> Value {
    Value::Object(
        pairs
            .into_iter()
            .map(|(k, v)| (k.to_string(), json::s(v)))
            .collect(),
    )
}

fn check(items: Vec<Value>) -> Value {
    obj(vec![("items", json::arr(items))])
}

fn first_result(reply: &Value) -> &Value {
    &reply.get("results").and_then(Value::as_array).unwrap()[0]
}

// ------------------------------------------------------------------
// The embedded core replaces the hook's own SHA-256.
// ------------------------------------------------------------------

#[test]
fn hook_session_names_still_hash_the_same() {
    let (mut engine, _dir) = engine("names");
    // A session ID with characters outside [A-Za-z0-9_-] is named by the
    // first 12 hex digits of its SHA-256, as before 1.5.0.
    hooks::handle(
        &mut engine,
        &json::parse(r#"{"hook_event_name":"SessionStart","session_id":"sess:one/two"}"#).unwrap(),
    );
    let listed = ok(
        &mut engine,
        "list_agents",
        obj(vec![("active_only", json::b(false))]),
    );
    let ids: Vec<&str> = listed
        .get("agents")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter_map(|row| row.get("agent_id").and_then(Value::as_str))
        .collect();
    assert_eq!(ids, vec!["hub.cc.7c3da6fa2743"]);
}

// ------------------------------------------------------------------
// seal_put
// ------------------------------------------------------------------

#[test]
fn seal_put_creates_and_owner_lineage_or_root_may_change() {
    let (mut engine, _dir) = engine("owners");
    team(&mut engine);
    let first = c1("one");
    let second = c1("two");
    let reply = ok(
        &mut engine,
        "seal_put",
        put(
            "w1a",
            vec![item(vec![("ref", "libellus:w1a/q1"), ("stamp", &first)])],
        ),
    );
    assert_eq!(
        json::dumps(&reply),
        json::dumps(&obj(vec![(
            "sealed",
            json::arr(vec![obj(vec![
                ("ref", json::s("libellus:w1a/q1")),
                ("stamp", json::s(&first)),
                ("state", json::s("open")),
                ("owner", json::s("w1a")),
            ])])
        )]))
    );
    // A sibling branch may not change it; the error names the owner.
    let refused = err(
        &mut engine,
        "seal_put",
        put(
            "w2",
            vec![item(vec![("ref", "libellus:w1a/q1"), ("stamp", &second)])],
        ),
    );
    assert!(refused.contains("owned by w1a"), "{refused}");
    // An agent the hub does not know is no root either.
    let refused = err(
        &mut engine,
        "seal_put",
        put(
            "stranger",
            vec![item(vec![("ref", "libellus:w1a/q1"), ("stamp", &second)])],
        ),
    );
    assert!(refused.contains("owned by w1a"), "{refused}");
    // The owner's parent, and the root, may; the owner stays w1a.
    for agent in ["w1", "lead", "w1a"] {
        let reply = ok(
            &mut engine,
            "seal_put",
            put(
                agent,
                vec![item(vec![("ref", "libellus:w1a/q1"), ("stamp", &second)])],
            ),
        );
        let sealed = &reply.get("sealed").and_then(Value::as_array).unwrap()[0];
        assert_eq!(text(sealed, "owner"), "w1a");
    }
    let listed = ok(&mut engine, "seal_ls", obj(vec![]));
    let row = &listed.get("seals").and_then(Value::as_array).unwrap()[0];
    assert_eq!(text(row, "updated_by"), "w1a");
}

#[test]
fn seal_put_expect_is_compare_and_set() {
    let (mut engine, _dir) = engine("cas");
    team(&mut engine);
    let (a, b, c) = (c1("a"), c1("b"), c1("c"));
    ok(
        &mut engine,
        "seal_put",
        put(
            "w1",
            vec![item(vec![("ref", "relatum:net/retry"), ("stamp", &a)])],
        ),
    );
    ok(
        &mut engine,
        "seal_put",
        put(
            "w1",
            vec![item(vec![
                ("ref", "relatum:net/retry"),
                ("stamp", &b),
                ("expect", &a),
            ])],
        ),
    );
    let stale = err(
        &mut engine,
        "seal_put",
        put(
            "w1",
            vec![item(vec![
                ("ref", "relatum:net/retry"),
                ("stamp", &c),
                ("expect", &a),
            ])],
        ),
    );
    assert!(stale.contains(&format!("current stamp {b}")), "{stale}");
    let none = err(
        &mut engine,
        "seal_put",
        put(
            "w1",
            vec![item(vec![
                ("ref", "relatum:net/new"),
                ("stamp", &c),
                ("expect", &a),
            ])],
        ),
    );
    assert!(none.contains("no seal yet"), "{none}");
}

#[test]
fn seal_put_checks_every_item_before_writing_any() {
    let (mut engine, dir) = engine("checks");
    team(&mut engine);
    let good = c1("x");
    let cases: Vec<(Value, &str)> = vec![
        (
            item(vec![("ref", "plan:objective"), ("stamp", &good)]),
            "plan_set and plan_supersede only",
        ),
        (
            item(vec![("ref", "no-colon"), ("stamp", &good)]),
            "has no ':'",
        ),
        (
            item(vec![("ref", "Tool:x"), ("stamp", &good)]),
            "must be a slug",
        ),
        (
            item(vec![("ref", "file:a b"), ("stamp", &good)]),
            "whitespace",
        ),
        (
            item(vec![
                ("ref", &format!("file:{}", "x".repeat(201))),
                ("stamp", &good),
            ]),
            "at most 200",
        ),
        (
            item(vec![("ref", "file:a"), ("stamp", "sha256-c9:00")]),
            "not a Sigillum stamp",
        ),
        (
            item(vec![
                ("ref", "file:a"),
                ("stamp", &good),
                ("state", "superseded"),
            ]),
            "needs replaced_by",
        ),
        (
            item(vec![("ref", "file:a"), ("stamp", &good), ("state", "done")]),
            "needs delivers",
        ),
        (
            item(vec![
                ("ref", "file:a"),
                ("stamp", &good),
                ("replaced_by", "file:b"),
            ]),
            "only with state superseded",
        ),
        (
            item(vec![
                ("ref", "file:a"),
                ("stamp", &good),
                ("state", "finished"),
            ]),
            "is not one of",
        ),
    ];
    for (bad, want) in cases {
        let reply = err(
            &mut engine,
            "seal_put",
            put(
                "w1",
                vec![item(vec![("ref", "file:fine.rs"), ("stamp", &good)]), bad],
            ),
        );
        assert!(reply.contains(want), "{want}: {reply}");
    }
    // Nothing was written by any of those calls.
    let listed = ok(&mut engine, "seal_ls", obj(vec![]));
    assert_eq!(
        listed.get("seals").and_then(Value::as_array).unwrap().len(),
        0
    );
    // A done seal's file deliverable must match the file on disk.
    std::fs::create_dir_all(dir.join("proj/src")).unwrap();
    std::fs::write(dir.join("proj/src/x.rs"), "fn x() {}\n").unwrap();
    let actual = c1("fn x() {}\n");
    let wrong = format!("file:src/x.rs@{}", c1("old"));
    let mut done = item(vec![
        ("ref", "plan-x:task-1"),
        ("stamp", &good),
        ("state", "done"),
    ]);
    if let Value::Object(pairs) = &mut done {
        pairs.push(("delivers".into(), json::arr(vec![json::s(&wrong)])));
    }
    let reply = err(&mut engine, "seal_put", put("w1", vec![done]));
    assert!(
        reply.contains("file:src/x.rs") && reply.contains(&actual),
        "{reply}"
    );
    let mut done = item(vec![
        ("ref", "plan-x:task-1"),
        ("stamp", &good),
        ("state", "done"),
    ]);
    if let Value::Object(pairs) = &mut done {
        pairs.push((
            "delivers".into(),
            json::arr(vec![json::s(format!("file:src/x.rs@{actual}"))]),
        ));
    }
    let reply = ok(&mut engine, "seal_put", put("w1", vec![done]));
    assert_eq!(
        text(
            &reply.get("sealed").and_then(Value::as_array).unwrap()[0],
            "state"
        ),
        "done"
    );
}

// ------------------------------------------------------------------
// seal_check and seal_ls
// ------------------------------------------------------------------

#[test]
fn seal_check_reports_current_stale_superseded_unknown_and_changed_deliverables() {
    let (mut engine, dir) = engine("check");
    team(&mut engine);
    let (a, b) = (c1("a"), c1("b"));
    ok(
        &mut engine,
        "seal_put",
        put(
            "w1",
            vec![item(vec![("ref", "libellus:w1/n1"), ("stamp", &a)])],
        ),
    );
    err(
        &mut engine,
        "seal_put",
        put(
            "w2",
            vec![item(vec![("ref", "libellus:w1/n1"), ("stamp", &b)])],
        ),
    );
    ok(
        &mut engine,
        "seal_put",
        put(
            "lead",
            vec![item(vec![("ref", "libellus:w1/n1"), ("stamp", &b)])],
        ),
    );
    let current = ok(
        &mut engine,
        "seal_check",
        check(vec![item(vec![("ref", "libellus:w1/n1"), ("stamp", &b)])]),
    );
    assert_eq!(text(first_result(&current), "status"), "current");
    let stale = ok(
        &mut engine,
        "seal_check",
        check(vec![item(vec![("ref", "libellus:w1/n1"), ("stamp", &a)])]),
    );
    let row = first_result(&stale);
    assert_eq!(text(row, "status"), "stale");
    assert_eq!(text(row, "stamp"), b);
    assert_eq!(text(row, "updated_by"), "lead");
    assert_eq!(text(row, "owner"), "w1");
    let unknown = ok(
        &mut engine,
        "seal_check",
        check(vec![item(vec![("ref", "libellus:w1/none"), ("stamp", &a)])]),
    );
    assert_eq!(
        json::dumps(first_result(&unknown)),
        r#"{"ref": "libellus:w1/none", "status": "unknown"}"#
    );
    // A stamp is needed for anything the hub does not hash itself.
    let need = err(
        &mut engine,
        "seal_check",
        check(vec![item(vec![("ref", "libellus:w1/n1")])]),
    );
    assert!(need.contains("stamp is required"), "{need}");
    // Superseded wins whatever stamp is held.
    let mut gone = item(vec![
        ("ref", "relatum:old"),
        ("stamp", &a),
        ("state", "superseded"),
        ("replaced_by", "relatum:new"),
    ]);
    ok(&mut engine, "seal_put", put("w1", vec![gone.clone()]));
    if let Value::Object(pairs) = &mut gone {
        pairs.retain(|(key, _)| key == "ref" || key == "stamp");
    }
    let replaced = ok(&mut engine, "seal_check", check(vec![gone]));
    let row = first_result(&replaced);
    assert_eq!(text(row, "status"), "superseded");
    assert_eq!(text(row, "replaced_by"), "relatum:new");
    // file: refs are hashed by the hub when no stamp is given.
    std::fs::write(dir.join("proj/lib.rs"), "pub fn f() {}\n").unwrap();
    let sealed = c1("pub fn f() {}\n");
    let mut done = item(vec![
        ("ref", "file:lib.rs"),
        ("stamp", &sealed),
        ("state", "done"),
    ]);
    if let Value::Object(pairs) = &mut done {
        pairs.push((
            "delivers".into(),
            json::arr(vec![json::s(format!("file:lib.rs@{sealed}"))]),
        ));
    }
    ok(&mut engine, "seal_put", put("w1", vec![done]));
    let fresh = ok(
        &mut engine,
        "seal_check",
        check(vec![item(vec![("ref", "file:lib.rs")])]),
    );
    assert_eq!(text(first_result(&fresh), "status"), "current");
    assert!(first_result(&fresh).get("delivers_changed").is_none());
    std::fs::write(dir.join("proj/lib.rs"), "pub fn f() { changed() }\n").unwrap();
    let moved = ok(
        &mut engine,
        "seal_check",
        check(vec![item(vec![("ref", "file:lib.rs")])]),
    );
    let row = first_result(&moved);
    assert_eq!(text(row, "status"), "stale");
    let changed = row
        .get("delivers_changed")
        .and_then(Value::as_array)
        .unwrap();
    assert_eq!(text(&changed[0], "ref"), "file:lib.rs");
    assert_eq!(text(&changed[0], "stamp"), c1("pub fn f() { changed() }\n"));
}

#[test]
fn seal_ls_filters_newest_first_and_pages() {
    let (mut engine, _dir) = engine("ls");
    team(&mut engine);
    for (agent, name) in [
        ("w1", "libellus:w1/a"),
        ("w2", "libellus:w2/b"),
        ("w1", "relatum:c"),
    ] {
        ok(
            &mut engine,
            "seal_put",
            put(agent, vec![item(vec![("ref", name), ("stamp", &c1(name))])]),
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let refs = |reply: &Value| -> Vec<String> {
        reply
            .get("seals")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .map(|row| text(row, "ref").to_string())
            .collect()
    };
    let all = ok(&mut engine, "seal_ls", obj(vec![]));
    assert_eq!(
        refs(&all),
        vec!["relatum:c", "libellus:w2/b", "libellus:w1/a"]
    );
    assert!(all.get("more").is_none());
    let mine = ok(&mut engine, "seal_ls", obj(vec![("owner", json::s("w1"))]));
    assert_eq!(refs(&mine), vec!["relatum:c", "libellus:w1/a"]);
    let notes = ok(
        &mut engine,
        "seal_ls",
        obj(vec![("prefix", json::s("libellus:"))]),
    );
    assert_eq!(refs(&notes), vec!["libellus:w2/b", "libellus:w1/a"]);
    let open = ok(
        &mut engine,
        "seal_ls",
        obj(vec![("state", json::s("done"))]),
    );
    assert!(refs(&open).is_empty());
    let page = ok(&mut engine, "seal_ls", obj(vec![("limit", json::i(1))]));
    assert_eq!(refs(&page), vec!["relatum:c"]);
    assert_eq!(page.get("more"), Some(&json::b(true)));
}

// ------------------------------------------------------------------
// Plan state
// ------------------------------------------------------------------

#[test]
fn plan_set_is_root_only_compare_and_set_and_stamped() {
    let (mut engine, _dir) = engine("plan");
    team(&mut engine);
    let empty = ok(&mut engine, "plan_get", obj(vec![]));
    assert_eq!(empty.get("objective"), Some(&Value::Null));
    assert_eq!(text(&empty, "plan_stamp"), c1("objective: \nnext: \n"));
    let child = err(
        &mut engine,
        "plan_set",
        obj(vec![
            ("agent_id", json::s("w1")),
            ("objective", json::s("x")),
        ]),
    );
    assert!(
        child.contains("only a root agent") && child.contains("\"lead\""),
        "{child}"
    );
    let unknown = err(
        &mut engine,
        "plan_set",
        obj(vec![
            ("agent_id", json::s("nobody")),
            ("objective", json::s("x")),
        ]),
    );
    assert!(unknown.contains("not registered"), "{unknown}");
    let set = ok(
        &mut engine,
        "plan_set",
        obj(vec![
            ("agent_id", json::s("lead")),
            ("objective", json::s("ship retry v2")),
            ("next_step", json::s("port the client")),
        ]),
    );
    assert_eq!(text(&set, "objective"), "ship retry v2");
    assert_eq!(text(&set, "next_step"), "port the client");
    let stamp = text(&set, "plan_stamp").to_string();
    assert_eq!(
        stamp,
        c1("objective: ship retry v2\nnext: port the client\n")
    );
    // Only next_step changes; the objective is kept.
    let moved = ok(
        &mut engine,
        "plan_set",
        obj(vec![
            ("agent_id", json::s("lead")),
            ("next_step", json::s("write tests")),
            ("expect", json::s(&stamp)),
        ]),
    );
    assert_eq!(text(&moved, "objective"), "ship retry v2");
    let late = err(
        &mut engine,
        "plan_set",
        obj(vec![
            ("agent_id", json::s("lead")),
            ("next_step", json::s("other")),
            ("expect", json::s(&stamp)),
        ]),
    );
    assert!(late.contains(text(&moved, "plan_stamp")), "{late}");
    let lines = err(
        &mut engine,
        "plan_set",
        obj(vec![
            ("agent_id", json::s("lead")),
            ("objective", json::s("a\nb")),
        ]),
    );
    assert!(lines.contains("one line"), "{lines}");
    // The plan rows are seals too, and seal_put may not touch them.
    let listed = ok(
        &mut engine,
        "seal_ls",
        obj(vec![("prefix", json::s("plan:"))]),
    );
    assert_eq!(
        listed.get("seals").and_then(Value::as_array).unwrap().len(),
        2
    );
}

fn supersede(
    engine: &mut Engine,
    agent: &str,
    slug: &str,
    paths: &[&str],
) -> Result<Value, String> {
    engine.call(
        "plan_supersede",
        &obj(vec![
            ("agent_id", json::s(agent)),
            ("slug", json::s(slug)),
            (
                "paths",
                json::arr(paths.iter().map(|p| json::s(*p)).collect()),
            ),
            ("replaced_by", json::s("file:src/net/retry_v2.rs")),
            ("reason", json::s("v1 dropped for v2")),
        ]),
    )
}

#[test]
fn plan_supersede_marks_lists_stamps_and_lifts() {
    let (mut engine, _dir) = engine("supersede");
    team(&mut engine);
    let child = supersede(&mut engine, "w1", "retry-v1", &["src/net/retry_v1/**"]).unwrap_err();
    assert!(child.contains("only a root agent"), "{child}");
    let missing = err(
        &mut engine,
        "plan_supersede",
        obj(vec![
            ("agent_id", json::s("lead")),
            ("slug", json::s("x")),
            ("reason", json::s("r")),
        ]),
    );
    assert!(missing.contains("replaced_by is required"), "{missing}");
    let bad = supersede(&mut engine, "lead", "Bad Slug", &["a"]).unwrap_err();
    assert!(bad.contains("slug"), "{bad}");
    supersede(&mut engine, "lead", "zeta", &["docs/old-*.md"]).unwrap();
    let plan = supersede(
        &mut engine,
        "lead",
        "retry-v1",
        &["./src\\net\\retry_v1\\**", "src/net/retry_v1.rs"],
    )
    .unwrap();
    let areas = plan.get("superseded").and_then(Value::as_array).unwrap();
    let slugs: Vec<&str> = areas.iter().map(|row| text(row, "slug")).collect();
    assert_eq!(slugs, vec!["retry-v1", "zeta"]);
    assert_eq!(
        json::dumps(&areas[0].get("paths").cloned().unwrap()),
        r#"["src/net/retry_v1/**", "src/net/retry_v1.rs"]"#
    );
    assert_eq!(text(&areas[0], "owner"), "lead");
    let canonical = "objective: \nnext: \n\
superseded retry-v1: paths=src/net/retry_v1/**,src/net/retry_v1.rs; replaced_by=file:src/net/retry_v2.rs; reason=v1 dropped for v2\n\
superseded zeta: paths=docs/old-*.md; replaced_by=file:src/net/retry_v2.rs; reason=v1 dropped for v2\n";
    assert_eq!(text(&plan, "plan_stamp"), c1(canonical));
    // The mark is a seal in state superseded.
    let checked = ok(
        &mut engine,
        "seal_check",
        check(vec![item(vec![("ref", "plan:superseded/zeta")])]),
    );
    assert_eq!(text(first_result(&checked), "status"), "superseded");
    let lifted = ok(
        &mut engine,
        "plan_supersede",
        obj(vec![
            ("agent_id", json::s("lead")),
            ("slug", json::s("zeta")),
            ("lift", json::b(true)),
        ]),
    );
    assert_eq!(
        lifted
            .get("superseded")
            .and_then(Value::as_array)
            .unwrap()
            .len(),
        1
    );
    let again = err(
        &mut engine,
        "plan_supersede",
        obj(vec![
            ("agent_id", json::s("lead")),
            ("slug", json::s("zeta")),
            ("lift", json::b(true)),
        ]),
    );
    assert!(again.contains("no superseded area"), "{again}");
}

// ------------------------------------------------------------------
// The gate
// ------------------------------------------------------------------

#[test]
fn acquire_lock_refuses_a_superseded_path_even_with_force() {
    let (mut engine, dir) = engine("gate");
    // Relative paths resolve against the working directory, as in 0.8.0.
    let at = |rel: &str| json::s(dir.join("proj").join(rel).display().to_string());
    team(&mut engine);
    supersede(&mut engine, "lead", "retry-v1", &["src/net/retry_v1/**"]).unwrap();
    for force in [false, true] {
        let reply = ok(
            &mut engine,
            "acquire_lock",
            obj(vec![
                ("document_path", at("src/net/retry_v1/client.rs")),
                ("agent_id", json::s("w1")),
                ("force", json::b(force)),
            ]),
        );
        assert_eq!(reply.get("acquired"), Some(&json::b(false)));
        assert_eq!(text(&reply, "superseded"), "retry-v1");
        assert_eq!(text(&reply, "replaced_by"), "file:src/net/retry_v2.rs");
        assert_eq!(text(&reply, "reason"), "v1 dropped for v2");
        assert_eq!(
            text(&reply, "error"),
            "paused: do not resume; replaced by file:src/net/retry_v2.rs (v1 dropped for v2)"
        );
    }
    // retry=true gives up at once instead of waiting out the timeout.
    let started = std::time::Instant::now();
    let reply = ok(
        &mut engine,
        "acquire_lock",
        obj(vec![
            ("document_path", at("src/net/retry_v1/client.rs")),
            ("agent_id", json::s("w1")),
            ("retry", json::b(true)),
            ("timeout_ms", json::f(3000.0)),
        ]),
    );
    assert_eq!(text(&reply, "superseded"), "retry-v1");
    assert!(started.elapsed() < std::time::Duration::from_millis(1500));
    // A list is all or nothing: the free path is not taken either.
    let reply = ok(
        &mut engine,
        "acquire_lock",
        obj(vec![
            (
                "document_path",
                json::arr(vec![at("src/free.rs"), at("src/net/retry_v1/a.rs")]),
            ),
            ("agent_id", json::s("w1")),
        ]),
    );
    assert_eq!(reply.get("acquired"), Some(&json::b(false)));
    assert!(text(&reply, "error").starts_with("paused: do not resume"));
    let paused = reply.get("superseded").and_then(Value::as_array).unwrap();
    assert_eq!(text(&paused[0], "document_path"), "src/net/retry_v1/a.rs");
    let held = ok(&mut engine, "list_locks", obj(vec![]));
    assert_eq!(
        held.get("locks").and_then(Value::as_array).map(|l| l.len()),
        Some(0),
        "{}",
        json::dumps(&held)
    );
    // best_effort takes the free one only.
    let reply = ok(
        &mut engine,
        "acquire_lock",
        obj(vec![
            (
                "document_path",
                json::arr(vec![at("src/free.rs"), at("src/net/retry_v1/a.rs")]),
            ),
            ("agent_id", json::s("w1")),
            ("best_effort", json::b(true)),
        ]),
    );
    assert_eq!(
        json::dumps(reply.get("acquired_paths").unwrap()),
        r#"["src/free.rs"]"#
    );
    // Paths outside the area, and the area after a lift, lock as before.
    let free = ok(
        &mut engine,
        "acquire_lock",
        obj(vec![
            ("document_path", at("src/net/retry_v2.rs")),
            ("agent_id", json::s("w1")),
        ]),
    );
    assert_eq!(free.get("acquired"), Some(&json::b(true)));
    ok(
        &mut engine,
        "plan_supersede",
        obj(vec![
            ("agent_id", json::s("lead")),
            ("slug", json::s("retry-v1")),
            ("lift", json::b(true)),
        ]),
    );
    let lifted = ok(
        &mut engine,
        "acquire_lock",
        obj(vec![
            ("document_path", at("src/net/retry_v1/client.rs")),
            ("agent_id", json::s("w1")),
        ]),
    );
    assert_eq!(lifted.get("acquired"), Some(&json::b(true)));
}

#[test]
fn the_write_hook_denies_a_superseded_path() {
    let (mut engine, dir) = engine("hookgate");
    hooks::handle(
        &mut engine,
        &json::parse(r#"{"hook_event_name":"SessionStart","session_id":"lead1"}"#).unwrap(),
    );
    supersede(
        &mut engine,
        "hub.cc.lead1",
        "retry-v1",
        &["src/net/retry_v1/**"],
    )
    .unwrap();
    for (tool, key) in [
        ("Write", "file_path"),
        ("Edit", "file_path"),
        ("MultiEdit", "file_path"),
        ("NotebookEdit", "notebook_path"),
    ] {
        let path = dir
            .join("proj/src/net/retry_v1/client.rs")
            .display()
            .to_string();
        let event = obj(vec![
            ("hook_event_name", json::s("PreToolUse")),
            ("tool_name", json::s(tool)),
            ("session_id", json::s("lead1")),
            ("agent_id", json::s("raw-sub")),
            ("agent_type", json::s("builder")),
            ("tool_input", obj(vec![(key, json::s(&path))])),
        ]);
        let reply = hooks::handle(&mut engine, &event).expect("a decision");
        let out = reply.get("hookSpecificOutput").unwrap();
        assert_eq!(
            out.get("permissionDecision"),
            Some(&json::s("deny")),
            "{tool}"
        );
        let reason = text(out, "permissionDecisionReason");
        assert!(
            reason.contains(
                "paused: do not resume; replaced by file:src/net/retry_v2.rs (v1 dropped for v2)"
            ),
            "{tool}: {reason}"
        );
        assert!(!reason.contains("locked by"), "{reason}");
    }
    // A write elsewhere is allowed (and locked) as before.
    let path = dir.join("proj/src/net/retry_v2.rs").display().to_string();
    let event = obj(vec![
        ("hook_event_name", json::s("PreToolUse")),
        ("tool_name", json::s("MultiEdit")),
        ("session_id", json::s("lead1")),
        ("tool_input", obj(vec![("file_path", json::s(&path))])),
    ]);
    let reply = hooks::handle(&mut engine, &event).expect("a decision");
    assert!(
        json::dumps(&reply).contains("\"allow\""),
        "{}",
        json::dumps(&reply)
    );
}

#[test]
fn seals_survive_reopen_and_compaction() {
    let (mut engine, dir) = engine("persist");
    team(&mut engine);
    ok(
        &mut engine,
        "seal_put",
        put(
            "w1",
            vec![item(vec![("ref", "libellus:w1/n"), ("stamp", &c1("n"))])],
        ),
    );
    supersede(&mut engine, "lead", "old", &["old/**"]).unwrap();
    let before = ok(&mut engine, "seal_ls", obj(vec![]));
    let stamp = text(&ok(&mut engine, "plan_get", obj(vec![])), "plan_stamp").to_string();
    drop(engine);
    let mut reopened =
        Engine::open(Some(&dir.join("store")), Some(&dir.join("proj")), "hub").unwrap();
    assert_eq!(
        json::dumps(&ok(&mut reopened, "seal_ls", obj(vec![]))),
        json::dumps(&before)
    );
    reopened.store.begin().unwrap();
    reopened.store.compact().unwrap();
    reopened.store.end();
    drop(reopened);
    let mut compacted =
        Engine::open(Some(&dir.join("store")), Some(&dir.join("proj")), "hub").unwrap();
    assert_eq!(
        json::dumps(&ok(&mut compacted, "seal_ls", obj(vec![]))),
        json::dumps(&before)
    );
    assert_eq!(
        text(&ok(&mut compacted, "plan_get", obj(vec![])), "plan_stamp"),
        stamp
    );
    // A lift is a delete record, read back as gone.
    ok(
        &mut compacted,
        "plan_supersede",
        obj(vec![
            ("agent_id", json::s("lead")),
            ("slug", json::s("old")),
            ("lift", json::b(true)),
        ]),
    );
    drop(compacted);
    let mut last = Engine::open(Some(&dir.join("store")), Some(&dir.join("proj")), "hub").unwrap();
    assert_eq!(
        ok(&mut last, "plan_get", obj(vec![]))
            .get("superseded")
            .and_then(Value::as_array)
            .map(|a| a.len()),
        Some(0)
    );
}

// ------------------------------------------------------------------
// coordinationhub gate
// ------------------------------------------------------------------

#[test]
fn gate_command_allows_denies_and_changes_nothing() {
    let hub = Hub::new("gate");
    // No store yet: allowed, and no store is created.
    let out = hub.run(&["gate", "src/a.rs", "--agent-id", "w1", "--json"]);
    assert_eq!(
        (out.code, out.stdout.trim()),
        (0, r#"{"allow":true}"#),
        "{}",
        out.stderr
    );
    assert!(!hub.store.join("coordination.jsonl").exists());
    hub.run(&["register", "lead"]);
    hub.run(&["register", "w1", "--parent-id", "lead"]);
    let calls = [(
        "plan_supersede",
        obj(vec![
            ("agent_id", json::s("lead")),
            ("slug", json::s("v1")),
            ("paths", json::arr(vec![json::s("src/v1/**")])),
            ("replaced_by", json::s("file:src/v2.rs")),
            ("reason", json::s("rewritten")),
        ]),
    )];
    hub.mcp(&calls);
    hub.run(&["acquire-lock", "src/held.rs", "lead"]);
    let journal = hub.store.join("coordination.jsonl");
    let before = std::fs::read(&journal).unwrap();
    let out = hub.run(&["gate", "src/v1/x.rs", "--agent-id", "w1", "--json"]);
    assert_eq!(out.code, 1);
    assert_eq!(
        out.stdout.trim(),
        r#"{"allow":false,"reason":"src/v1/x.rs: paused: do not resume; replaced by file:src/v2.rs (rewritten)","superseded":"v1"}"#
    );
    let out = hub.run(&["gate", "src/v1/x.rs", "--agent-id", "w1"]);
    assert_eq!(
        (out.code, out.stdout.trim()),
        (
            1,
            "src/v1/x.rs: paused: do not resume; replaced by file:src/v2.rs (rewritten)"
        )
    );
    let out = hub.run(&["gate", "src/held.rs", "--agent-id", "w1", "--json"]);
    assert_eq!(out.code, 1);
    let value = json::parse(&out.stdout).unwrap();
    assert_eq!(text(&value, "locked_by"), "lead");
    assert!(
        text(&value, "reason").contains("is locked by lead"),
        "{}",
        out.stdout
    );
    // The holder itself may write it; other files are free.
    let out = hub.run(&["gate", "src/held.rs", "--agent-id", "lead", "--json"]);
    assert_eq!((out.code, out.stdout.trim()), (0, r#"{"allow":true}"#));
    let out = hub.run(&["gate", "src/v2.rs", "--agent-id", "ghost"]);
    assert_eq!((out.code, out.stdout.trim()), (0, "allow: src/v2.rs"));
    // Nothing was written: no lock, no agent.
    assert_eq!(std::fs::read(&journal).unwrap(), before);
    let agents = hub.json(&["list-agents"]);
    assert!(!json::dumps(&agents).contains("ghost"));
    // Bad arguments exit 2 with the usage and what is wrong.
    for (args, want) in [
        (vec!["gate", "src/a.rs"], "--agent-id is required"),
        (vec!["gate", "--agent-id", "w1"], "PATH is required"),
        (
            vec!["gate", "a.rs", "b.rs", "--agent-id", "w1"],
            "one PATH only",
        ),
        (
            vec!["gate", "a.rs", "--agent-id", "w1", "--wobble"],
            "unknown option \"--wobble\"",
        ),
        (
            vec!["gate", "a.rs", "--agent-id"],
            "--agent-id needs a value",
        ),
    ] {
        let out = hub.run_bare(&args, None);
        assert_eq!(out.code, 2, "{args:?}");
        assert!(
            out.stderr
                .starts_with("usage: coordinationhub gate PATH --agent-id AGENT"),
            "{}",
            out.stderr
        );
        assert!(out.stderr.contains(want), "{args:?}: {}", out.stderr);
    }
    let out = hub.run_bare(&["gate", "--help"], None);
    assert_eq!(out.code, 0);
    assert!(
        out.stdout.contains("Exit 0 allow, 1 deny"),
        "{}",
        out.stdout
    );
    // --name=value works too.
    let out = hub.run(&["gate", "src/v1/x.rs", "--agent-id=w1", "-j"]);
    assert_eq!(out.code, 1, "{}{}", out.stdout, out.stderr);
}

/// `gate` and `plan` are read before the argparse port, as `hook` and
/// `ready` are: the top-level help and the command lists stay as recorded
/// (the goldens in tests/argparse_goldens.rs pin them byte for byte).
#[test]
fn gate_and_plan_stay_out_of_the_recorded_command_line() {
    let hub = Hub::new("nohelp");
    let out = hub.run_bare(&["--help"], None);
    assert_eq!(out.code, 0);
    assert!(
        !out.stdout.contains("gate") && !out.stdout.contains(",plan"),
        "{}",
        out.stdout
    );
    assert!(!out.stdout.contains("seals"), "{}", out.stdout);
    let out = hub.run_bare(&["bogus-command"], None);
    assert!(
        !out.stderr.contains("gate") && !out.stderr.contains("seals"),
        "{}",
        out.stderr
    );
}

#[test]
fn plan_command_prints_the_plan_and_changes_nothing() {
    let hub = Hub::new("plancmd");
    // No store: an empty plan, exit 0, no store created.
    let out = hub.run(&["plan", "--json"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let empty = json::parse(&out.stdout).unwrap();
    assert_eq!(empty.get("objective"), Some(&Value::Null));
    assert_eq!(empty.get("next_step"), Some(&Value::Null));
    assert_eq!(json::dumps(empty.get("superseded").unwrap()), "[]");
    assert_eq!(text(&empty, "plan_stamp"), c1("objective: \nnext: \n"));
    assert!(!hub.store.join("coordination.jsonl").exists());
    hub.run(&["register", "lead"]);
    let calls = [
        (
            "plan_set",
            obj(vec![
                ("agent_id", json::s("lead")),
                ("objective", json::s("ship v2")),
                ("next_step", json::s("port the client")),
            ]),
        ),
        (
            "plan_supersede",
            obj(vec![
                ("agent_id", json::s("lead")),
                ("slug", json::s("v1")),
                (
                    "paths",
                    json::arr(vec![json::s("src/v1/**"), json::s("docs/v1.md")]),
                ),
                ("replaced_by", json::s("file:src/v2.rs")),
                ("reason", json::s("rewritten")),
            ]),
        ),
        ("plan_get", obj(vec![])),
    ];
    let replies = hub.mcp(&calls);
    let wanted = replies[2]
        .get("content")
        .and_then(Value::as_array)
        .and_then(|items| items[0].get("text"))
        .and_then(Value::as_str)
        .unwrap()
        .to_string();
    let journal = hub.store.join("coordination.jsonl");
    let before = std::fs::read(&journal).unwrap();
    let out = hub.run(&["plan", "--json"]);
    assert_eq!((out.code, out.stdout.trim()), (0, wanted.as_str()));
    let out = hub.run(&["plan"]);
    assert_eq!(out.code, 0);
    let stamp = text(&json::parse(&wanted).unwrap(), "plan_stamp").to_string();
    assert_eq!(
        out.stdout,
        format!(
            "Objective: ship v2\nNext step: port the client\nSuperseded v1: src/v1/**, docs/v1.md; replaced by file:src/v2.rs (rewritten)\nPlan stamp: {stamp}\n"
        )
    );
    assert_eq!(std::fs::read(&journal).unwrap(), before);
    let out = hub.run(&["plan", "--wobble"]);
    assert_eq!(out.code, 2);
    assert!(out.stderr.contains("unexpected argument"), "{}", out.stderr);
}

// ------------------------------------------------------------------
// coordinationhub seals (1.6.0)
// ------------------------------------------------------------------

fn mcp_text(reply: &Value) -> String {
    reply
        .get("content")
        .and_then(Value::as_array)
        .and_then(|items| items[0].get("text"))
        .and_then(Value::as_str)
        .unwrap()
        .to_string()
}

fn dir_listing(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn seals_command_lists_what_seal_ls_lists_and_changes_nothing() {
    let hub = Hub::new("sealscmd");
    // No store: an empty list, exit 0, nothing created.
    let before_dir = dir_listing(&hub.store);
    let out = hub.run(&["seals", "--json"]);
    assert_eq!(
        (out.code, out.stdout.as_str()),
        (0, "{\"seals\":[]}\n"),
        "{}",
        out.stderr
    );
    let out = hub.run(&["seals"]);
    assert_eq!((out.code, out.stdout.as_str()), (0, "No seals\n"));
    let out = hub.run(&["seals", "--json", "--owner", "w1", "--state", "done"]);
    assert_eq!((out.code, out.stdout.as_str()), (0, "{\"seals\":[]}\n"));
    assert_eq!(dir_listing(&hub.store), before_dir);
    let missing = hub.store.join("not-made");
    let out = hub.run_bare(
        &[
            "seals",
            "--json",
            "--storage-dir",
            missing.to_str().unwrap(),
        ],
        None,
    );
    assert_eq!(
        (out.code, out.stdout.as_str()),
        (0, "{\"seals\":[]}\n"),
        "{}",
        out.stderr
    );
    assert!(!missing.exists());

    hub.run(&["register", "lead"]);
    hub.run(&["register", "w1", "--parent-id", "lead"]);
    std::fs::write(hub.project.join("a.rs"), "fn a() {}\n").unwrap();
    let a = format!("file:a.rs@{}", c1("fn a() {}\n"));
    let s1 = c1("one");
    let s2 = c1("two");
    let s3 = c1("three");
    let calls = [
        (
            "seal_put",
            put(
                "w1",
                vec![item(vec![("ref", "libellus:main/q1"), ("stamp", &s1)])],
            ),
        ),
        (
            "seal_put",
            put(
                "w1",
                vec![Value::Object(vec![
                    ("ref".to_string(), json::s("file:a.rs")),
                    ("stamp".to_string(), json::s(&s2)),
                    ("state".to_string(), json::s("done")),
                    ("delivers".to_string(), json::arr(vec![json::s(&a)])),
                ])],
            ),
        ),
        (
            "seal_put",
            put(
                "lead",
                vec![item(vec![
                    ("ref", "relatum:net/old"),
                    ("stamp", &s3),
                    ("state", "superseded"),
                    ("replaced_by", "relatum:net/new"),
                ])],
            ),
        ),
        ("seal_ls", obj(vec![])),
        (
            "seal_ls",
            obj(vec![("owner", json::s("w1")), ("state", json::s("done"))]),
        ),
        (
            "seal_ls",
            obj(vec![("state", json::s("open")), ("limit", json::i(6))]),
        ),
        (
            "seal_ls",
            obj(vec![("prefix", json::s("relatum:")), ("limit", json::i(1))]),
        ),
        ("seal_ls", obj(vec![("limit", json::i(1))])),
    ];
    let replies = hub.mcp(&calls);
    for reply in &replies[..3] {
        assert!(!mcp_text(reply).contains("Error"), "{}", mcp_text(reply));
    }
    let journal = hub.store.join("coordination.jsonl");
    let before = std::fs::read(&journal).unwrap();
    // --json is exactly the seal_ls reply for the same filters.
    for (args, reply) in [
        (vec!["seals", "--json"], &replies[3]),
        (
            vec!["seals", "--json", "--owner", "w1", "--state", "done"],
            &replies[4],
        ),
        (
            vec!["seals", "--json", "--state", "open", "--limit", "6"],
            &replies[5],
        ),
        (
            vec!["seals", "-j", "--prefix=relatum:", "--limit=1"],
            &replies[6],
        ),
        (vec!["seals", "--json", "--limit", "1"], &replies[7]),
    ] {
        let out = hub.run(&args);
        assert_eq!(
            (out.code, out.stdout.trim()),
            (0, mcp_text(reply).as_str()),
            "{args:?}: {}",
            out.stderr
        );
    }
    assert!(mcp_text(&replies[7]).contains("\"more\":true"));
    // The readable list: newest first, then the count.
    let out = hub.run(&["seals"]);
    assert_eq!(out.code, 0);
    assert_eq!(
        out.stdout,
        format!(
            "relatum:net/old  superseded  lead  {s3}  -> relatum:net/new\nfile:a.rs  done  w1  {s2}\nlibellus:main/q1  open  w1  {s1}\n3 seals\n"
        )
    );
    let out = hub.run(&["seals", "--state", "open"]);
    assert_eq!(
        out.stdout,
        format!("libellus:main/q1  open  w1  {s1}\n1 seal\n")
    );
    let out = hub.run(&["seals", "--limit", "1"]);
    assert_eq!(out.stdout, format!("relatum:net/old  superseded  lead  {s3}  -> relatum:net/new\n1 seals (more match; raise --limit)\n"));
    let out = hub.run(&["seals", "--owner", "ghost", "--namespace", "x"]);
    assert_eq!((out.code, out.stdout.as_str()), (0, "No seals\n"));
    // Nothing was written and no one registered.
    assert_eq!(std::fs::read(&journal).unwrap(), before);
    assert!(!json::dumps(&hub.json(&["list-agents"])).contains("ghost"));
    // Bad arguments exit 2 with the usage and what is wrong.
    for (args, want) in [
        (
            vec!["seals", "--state", "closed"],
            "--state must be one of open, done, superseded",
        ),
        (
            vec!["seals", "--limit", "0"],
            "--limit must be a whole number, 1 or more",
        ),
        (
            vec!["seals", "--limit", "x"],
            "--limit must be a whole number",
        ),
        (vec!["seals", "--owner"], "--owner needs a value"),
        (
            vec!["seals", "--wobble"],
            "unexpected argument \"--wobble\"",
        ),
        (vec!["seals", "extra"], "unexpected argument \"extra\""),
    ] {
        let out = hub.run_bare(&args, None);
        assert_eq!(out.code, 2, "{args:?}");
        assert!(
            out.stderr
                .starts_with("usage: coordinationhub seals [--json]"),
            "{}",
            out.stderr
        );
        assert!(out.stderr.contains(want), "{args:?}: {}", out.stderr);
        assert!(out.stdout.is_empty());
    }
    let out = hub.run_bare(&["seals", "-h"], None);
    assert_eq!(out.code, 0);
    assert!(
        out.stdout.contains("as seal_ls does. Changes nothing."),
        "{}",
        out.stdout
    );
}

/// Compatibility (1.6.0): an item key this version does not know, as a
/// newer Mem-Harness feed may send, is ignored, never an error. It gives no
/// authority: owner stays the caller, `force` overrides nothing, and the
/// key is not stored. The checks on the known keys stay strict.
#[test]
fn seal_items_tolerate_unknown_keys_without_granting_anything() {
    let hub = Hub::new("sealcompat");
    hub.run(&["register", "lead"]);
    hub.run(&["register", "w1", "--parent-id", "lead"]);
    hub.run(&["register", "w2", "--parent-id", "lead"]);
    let s1 = c1("one");
    let s2 = c1("two");
    let extra = |pairs: Vec<(&str, Value)>| {
        Value::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    };
    let calls = [
        (
            "seal_put",
            put(
                "w1",
                vec![extra(vec![
                    ("ref", json::s("libellus:main/q1")),
                    ("stamp", json::s(&s1)),
                    ("owner", json::s("lead")),
                    (
                        "feed",
                        json::obj(vec![
                            ("source", json::s("mem-harness")),
                            ("seq", json::i(7)),
                        ]),
                    ),
                    ("note", json::s("from a newer feed")),
                ])],
            ),
        ),
        (
            "seal_put",
            put(
                "w2",
                vec![extra(vec![
                    ("ref", json::s("libellus:main/q1")),
                    ("stamp", json::s(&s2)),
                    ("force", json::b(true)),
                ])],
            ),
        ),
        (
            "seal_put",
            put(
                "w1",
                vec![extra(vec![
                    ("ref", json::s("libellus:main/q2")),
                    ("stamp", json::s("nope")),
                    ("later", json::b(true)),
                ])],
            ),
        ),
        (
            "seal_check",
            obj(vec![(
                "items",
                json::arr(vec![extra(vec![
                    ("ref", json::s("libellus:main/q1")),
                    ("stamp", json::s(&s1)),
                    ("why", json::s("x")),
                ])]),
            )]),
        ),
        ("seal_ls", obj(vec![])),
    ];
    let replies = hub.mcp(&calls);
    let first = mcp_text(&replies[0]);
    assert!(first.contains("\"owner\":\"w1\""), "{first}");
    let (second, is_error) = common::tool_text(&replies[1]);
    assert!(is_error && second.contains("is owned by w1"), "{second}");
    let (third, is_error) = common::tool_text(&replies[2]);
    assert!(
        is_error && third.contains("is not a Sigillum stamp"),
        "{third}"
    );
    assert!(
        mcp_text(&replies[3]).contains("\"current\""),
        "{}",
        mcp_text(&replies[3])
    );
    let listed = mcp_text(&replies[4]);
    assert!(
        listed.contains(&s1) && !listed.contains("feed") && !listed.contains("newer"),
        "{listed}"
    );
    let journal = std::fs::read_to_string(hub.store.join("coordination.jsonl")).unwrap();
    assert!(
        !journal.contains("mem-harness") && !journal.contains("from a newer feed"),
        "{journal}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn gate_denies_macos_apfs_case_variants_under_superseded_area() {
    let hub = common::Hub::new("macos-apfs-gate");
    let proj = hub.project.clone();
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(proj.join("src/secret.rs"), "fn secret() {}\n").unwrap();
    let canon = proj.canonicalize().unwrap();
    let upper_proj = canon.to_string_lossy().to_uppercase();

    let replies = hub.mcp(&[
        (
            "register_agent",
            obj(vec![
                ("agent_id", json::s("main")),
                ("role", json::s("coordinator")),
            ]),
        ),
        (
            "plan_supersede",
            obj(vec![
                ("agent_id", json::s("main")),
                ("slug", json::s("old-src")),
                ("paths", json::arr(vec![json::s("src/*")])),
                ("replaced_by", json::s("file:v2/secret.rs")),
                ("reason", json::s("moved")),
            ]),
        ),
    ]);
    assert!(!common::tool_text(&replies[1]).1, "{:?}", replies[1]);

    let root = canon.to_string_lossy().into_owned();
    let cases = [
        "src/secret.rs".to_string(),
        "SRC/SECRET.RS".to_string(),
        "SRC/new_file.rs".to_string(),
        format!("{root}/SRC/SECRET.RS"),
        format!("{upper_proj}/src/secret.rs"),
        proj.join("src/secret.rs").to_string_lossy().into_owned(),
    ];
    for target in &cases {
        let out = hub.run(&[
            "gate",
            target,
            "--agent-id",
            "main",
            "--json",
            "--project-root",
            &root,
        ]);
        assert_eq!(
            out.code, 1,
            "gate must deny macOS APFS variant {target:?}: stdout={} stderr={}",
            out.stdout, out.stderr
        );
        assert!(
            out.stdout.contains(r#""allow":false"#) && out.stdout.contains("old-src"),
            "unexpected gate json for {target:?}: {}",
            out.stdout
        );
    }
}
