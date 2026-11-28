//! `coordinationhub ready [--json]`: the one-line readiness the harness reads.
//! The hub has nothing to build, so it is always ready; the summary carries
//! the facts an agent or a lead acts on.

use crate::act_board;
use crate::act_identity;
use crate::db::{self, State};
use crate::json::{self, Value};
use crate::names;
use crate::util;
use std::path::Path;

/// The summary line: "3 agents, 1 quiet for 42 min, 0 locks, 2 hand-backs waiting".
pub fn summary(state: &State) -> String {
    let active = state.agents.iter().filter(|a| a.status == "active").count();
    let quiet = act_identity::quiet_rows(state, 600.0);
    let now = util::now();
    let locks = state
        .locks
        .iter()
        .filter(|lock| now < lock.locked_at + lock.lock_ttl)
        .count();
    let waiting = act_board::hand_backs_waiting(state);
    let mut parts = vec![format!("{active} agent{}", plural(active as i64))];
    if let Some(first) = quiet.first() {
        let secs = first
            .get("quiet_for_s")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let how = act_identity::quiet_text(secs as f64);
        parts.push(if quiet.len() == 1 {
            format!("1 quiet for {how}")
        } else {
            format!("{} quiet, longest {how}", quiet.len())
        });
    }
    parts.push(format!("{locks} lock{}", plural(locks as i64)));
    parts.push(format!("{waiting} hand-back{} waiting", plural(waiting)));
    parts.join(", ")
}

fn plural(count: i64) -> &'static str {
    if count == 1 {
        ""
    } else {
        "s"
    }
}

/// The readiness object. `storage` is where the journal is (or would be).
pub fn report(storage: &Path, state: Option<&State>) -> Value {
    let (state_name, text, fix) = match state {
        Some(state) => ("ready", summary(state), Value::Null),
        None => (
            "missing",
            "no store yet; the first register_agent creates it".to_string(),
            Value::Null,
        ),
    };
    let _ = storage;
    json::obj(vec![
        ("tool", json::s("hub")),
        ("version", json::s(crate::VERSION)),
        ("ready", json::b(true)),
        ("state", json::s(state_name)),
        ("summary", json::s(names::prefixed(&text, &names::prefix()))),
        ("fix", fix),
    ])
}

/// Runs `ready`: prints one line and returns the exit code (0 even when the
/// store does not exist yet; 1 only when the store cannot be read).
pub fn run(
    storage_dir: Option<&Path>,
    project_root: Option<&Path>,
    namespace: &str,
    as_json: bool,
) -> i32 {
    let detected = project_root.map(util::soft_resolve).or_else(|| {
        util::detect_project_root(&std::env::current_dir().unwrap_or_else(|_| ".".into()))
    });
    let storage = db::resolve_storage(storage_dir, detected.as_deref());
    let value = if storage.join("coordination.jsonl").exists() {
        match crate::Engine::open(storage_dir, project_root, namespace) {
            Ok(mut engine) => {
                let _ = engine.store.begin();
                let value = report(&storage, Some(&engine.store.state));
                engine.store.end();
                value
            }
            Err(err) => {
                eprintln!("Error: {err}");
                return 1;
            }
        }
    } else {
        report(&storage, None)
    };
    if as_json {
        println!("{}", json::dumps_tight(&value));
    } else {
        println!(
            "{}",
            value.get("summary").and_then(Value::as_str).unwrap_or("")
        );
    }
    0
}
