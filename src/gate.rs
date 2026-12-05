//! `coordinationhub gate PATH --agent-id AGENT [--json]`: may this agent
//! write this file now? The question the write hook asks, answered without
//! changing anything: no lock is taken, no agent registered, no store
//! created. Exit 0 allows; exit 1 denies, with the reason on stdout; exit 2
//! is an error (a store that cannot be read).

use crate::act_lock;
use crate::act_seal;
use crate::db::{self, State};
use crate::json::{self, Value};
use crate::util;
use std::path::Path;

/// The decision for `norm` (a path as `normalize_path` gives it):
/// `{"allow": true}` or `{"allow": false, "reason", "superseded"?,
/// "locked_by"?}`. A superseded plan area comes first; a live lock of
/// another agent on the file denies too.
pub fn decide(state: &State, norm: &str, agent: &str, worktree: Option<&str>) -> Value {
    let area = act_seal::superseded_for(state, norm);
    let held = act_lock::write_blockers(state, norm, agent, worktree);
    if area.is_none() && held.is_empty() {
        return json::obj(vec![("allow", json::b(true))]);
    }
    let reason = match (area, held.first()) {
        (Some(area), _) => format!("{norm}: {}", act_seal::paused_text(area)),
        (None, Some(lock)) => format!(
            "{norm} is locked by {} until {}; do not edit it now: message the holder (send_message), wait (wait_for_locks), or work on another file",
            lock.locked_by,
            util::local_stamp(lock.locked_at + lock.lock_ttl)
        ),
        (None, None) => String::new(),
    };
    let mut pairs = vec![("allow", json::b(false)), ("reason", json::s(reason))];
    if let Some(area) = area {
        pairs.push(("superseded", json::s(area.seal_ref.trim_start_matches("plan:superseded/"))));
    }
    if let Some(lock) = held.first() {
        pairs.push(("locked_by", json::s(&lock.locked_by)));
    }
    json::obj(pairs)
}

/// Runs `gate` and returns its exit code.
pub fn run(storage_dir: Option<&Path>, project_root: Option<&Path>, path: &str, agent: &str, as_json: bool) -> i32 {
    let detected = project_root.map(util::soft_resolve).or_else(|| {
        util::detect_project_root(&std::env::current_dir().unwrap_or_else(|_| ".".into()))
    });
    let storage = db::resolve_storage(storage_dir, detected.as_deref());
    let norm = util::normalize_path(path, detected.as_deref());
    let worktree = detected.as_deref().map(util::path_str);
    let value = if storage.join("coordination.jsonl").exists() {
        match db::Store::open(&storage) {
            Ok(store) => decide(&store.state, &norm, agent, worktree.as_deref()),
            Err(err) => {
                eprintln!("Error: {err}");
                return 2;
            }
        }
    } else {
        json::obj(vec![("allow", json::b(true))])
    };
    let allow = value.get("allow").and_then(Value::as_bool) == Some(true);
    if as_json {
        println!("{}", json::dumps_tight(&value));
    } else if allow {
        println!("allow: {norm}");
    } else {
        println!("{}", value.get("reason").and_then(Value::as_str).unwrap_or("denied"));
    }
    if allow {
        0
    } else {
        1
    }
}
