//! `coordinationhub gate PATH --agent-id AGENT [--json]`: may this agent
//! write this file now? The question the write hook asks, answered without
//! changing anything: no lock is taken, no agent registered, no store
//! created. Exit 0 allows; exit 1 denies, with the reason on stdout; exit 2
//! is an error (bad arguments, or a store that cannot be read).
//!
//! Also `coordinationhub plan [--json]`: the plan as `plan_get` gives it,
//! read the same way (an empty plan when there is no store), and
//! `coordinationhub seals [--json] [filters]`: the `seal_ls` reply for the
//! same filters (`{"seals":[]}` when there is no store).
//!
//! Like `hook` and `ready`, all three are read before the 0.8.0 argparse port, so
//! the recorded command lists and top-level help are unchanged.

use crate::act_lock;
use crate::act_seal;
use crate::db::{self, State};
use crate::json::{self, Value};
use crate::util;
use std::path::Path;

/// The decision for `norm` (a path as `normalize_path` gives it):
/// `{"allow": true}` or `{"allow": false, "reason", "superseded"?,
/// "locked_by"?, "scope_violation"?}`. A superseded plan area comes first;
/// a live lock of another agent or a declared agent scope violation denies
/// too, even without prior `acquire_lock`.
pub fn decide(state: &State, norm: &str, agent: &str, worktree: Option<&str>) -> Value {
    if let Some(blocked) = crate::ratchet::blocked_session(state, agent) {
        let reason = blocked.resume_block_reason.unwrap_or_else(|| {
            format!(
                "agent {agent:?} is permanently locked out by Zero-Reuse Failed-Agent Ratchet (outcome={}); spawn a fresh worker",
                blocked.outcome
            )
        });
        return json::obj(vec![
            ("allow", json::b(false)),
            ("error", json::s("zero_reuse_ratchet")),
            ("reason", json::s(reason)),
            ("directive", json::s("SPAWN_FRESH_WORKER")),
        ]);
    }
    if let Some(barrier) = crate::wave_barrier::lock_barrier_refusal(state, agent) {
        let reason = barrier
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("blocked by wave curation barrier")
            .to_string();
        let err = barrier
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("wave_barrier");
        return json::obj(vec![
            ("allow", json::b(false)),
            ("error", json::s(err)),
            ("reason", json::s(reason)),
        ]);
    }
    let area = act_seal::superseded_for(state, norm);
    let held = act_lock::write_blockers(state, norm, agent, worktree);
    let project_root = worktree.map(Path::new);
    let scope = act_lock::scope_violation(state, norm, agent, project_root);
    if area.is_none() && held.is_empty() && scope.is_none() {
        return json::obj(vec![("allow", json::b(true))]);
    }
    let reason = match (area, held.first(), scope.as_ref()) {
        (Some(area), _, _) => format!("{norm}: {}", act_seal::paused_text(area)),
        (None, Some(lock), _) => format!(
            "{norm} is locked by {} until {}; do not edit it now: message the holder (send_message), wait (wait_for_locks), or work on another file",
            lock.locked_by,
            util::local_stamp(lock.locked_at + lock.lock_ttl)
        ),
        (None, None, Some(hit)) => format!(
            "{norm} is outside {agent}'s declared scope {}; do not edit it: work on a file inside that scope, or ask the agent that set the scope to widen it (update_agent_status with scope)",
            hit.get("declared_scope")
                .map(json::py_repr)
                .unwrap_or_else(|| "[]".to_string())
        ),
        (None, None, None) => String::new(),
    };
    let mut pairs = vec![("allow", json::b(false)), ("reason", json::s(reason))];
    if let Some(area) = area {
        pairs.push((
            "superseded",
            json::s(area.seal_ref.trim_start_matches("plan:superseded/")),
        ));
    }
    if let Some(lock) = held.first() {
        pairs.push(("locked_by", json::s(&lock.locked_by)));
    }
    if let Some(hit) = scope {
        pairs.push(("scope_violation", hit));
    }
    json::obj(pairs)
}

pub const USAGE: &str = "usage: coordinationhub gate PATH --agent-id AGENT [--json] [--storage-dir DIR] [--project-root DIR] [--namespace NS]";

const HELP: &str = "May an agent write a file now? Changes nothing.\n\n  PATH                the file the agent wants to write\n  --agent-id AGENT    the agent that wants to write it (required)\n  -j, --json          print {\"allow\": ...} as JSON\n  --storage-dir DIR   the store (default: as for every command)\n  --project-root DIR  the project root (default: as for every command)\n  --namespace NS      accepted for symmetry; no effect\n\nExit 0 allow, 1 deny (reason on stdout), 2 bad arguments or unreadable store.";

/// The parsed arguments of `gate`.
#[derive(Debug, Default, PartialEq)]
pub struct Args {
    pub path: String,
    pub agent: String,
    pub json: bool,
    pub allow_home_root: bool,
    pub storage: Option<std::path::PathBuf>,
    pub project: Option<std::path::PathBuf>,
}

/// Parses the arguments after `gate`. `Ok(None)` is `-h`/`--help`.
pub fn parse(args: &[String]) -> Result<Option<Args>, String> {
    let mut out = Args::default();
    let mut path: Option<String> = None;
    let mut agent: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
            _ => (arg, None),
        };
        let mut value = |flag: &str| -> Result<String, String> {
            if let Some(value) = inline.clone() {
                return Ok(value);
            }
            index += 1;
            args.get(index)
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match name {
            "-h" | "--help" => return Ok(None),
            "-j" | "--json" => out.json = true,
            "--allow-home-root" => out.allow_home_root = true,
            "--agent-id" => agent = Some(value("--agent-id")?),
            "--storage-dir" => out.storage = Some(value("--storage-dir")?.into()),
            "--project-root" => out.project = Some(value("--project-root")?.into()),
            "--namespace" => {
                value("--namespace")?;
            }
            "--" => {
                for rest in &args[index + 1..] {
                    if path.replace(rest.clone()).is_some() {
                        return Err(format!("one PATH only (got another: {rest:?})"));
                    }
                }
                break;
            }
            other if other.starts_with('-') && other.len() > 1 => {
                return Err(format!("unknown option {other:?}"));
            }
            other => {
                if path.replace(other.to_string()).is_some() {
                    return Err(format!("one PATH only (got another: {other:?})"));
                }
            }
        }
        index += 1;
    }
    out.path = path
        .filter(|p| !p.is_empty())
        .ok_or("PATH is required: the file the agent wants to write")?;
    out.agent = agent
        .filter(|a| !a.is_empty())
        .ok_or("--agent-id is required: the agent that wants to write")?;
    Ok(Some(out))
}

/// Entry from `cli::main` with the arguments after `gate`.
pub fn main(args: &[String]) -> i32 {
    match parse(args) {
        Ok(Some(args)) => run_with_home(
            args.storage.as_deref(),
            args.project.as_deref(),
            args.allow_home_root,
            &args.path,
            &args.agent,
            args.json,
        ),
        Ok(None) => {
            println!("{USAGE}\n\n{HELP}");
            0
        }
        Err(err) => {
            eprintln!("{USAGE}\ncoordinationhub gate: error: {err}");
            2
        }
    }
}

/// Runs `gate` and returns its exit code.
pub fn run(
    storage_dir: Option<&Path>,
    project_root: Option<&Path>,
    path: &str,
    agent: &str,
    as_json: bool,
) -> i32 {
    run_with_home(storage_dir, project_root, false, path, agent, as_json)
}

pub fn run_with_home(
    storage_dir: Option<&Path>,
    project_root: Option<&Path>,
    allow_home_root: bool,
    path: &str,
    agent: &str,
    as_json: bool,
) -> i32 {
    let detected = match crate::root_guard::resolve_project_root(project_root, allow_home_root) {
        Ok(root) => root,
        Err(err) => {
            eprintln!("Error: {err}");
            return 2;
        }
    };
    let norm = util::normalize_path(path, detected.as_deref());
    let worktree = detected.as_deref().map(util::path_str);
    let value = match read_state_for(storage_dir, detected.as_deref()) {
        Ok(Some(state)) => decide(&state, &norm, agent, worktree.as_deref()),
        Ok(None) => json::obj(vec![("allow", json::b(true))]),
        Err(err) => {
            eprintln!("Error: {err}");
            return 2;
        }
    };
    let allow = value.get("allow").and_then(Value::as_bool) == Some(true);
    if as_json {
        println!("{}", json::dumps_tight(&value));
    } else if allow {
        println!("allow: {norm}");
    } else {
        println!(
            "{}",
            value
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("denied")
        );
    }
    if allow {
        0
    } else {
        1
    }
}

/// The store's state as it is, read without writing anything, or None when
/// there is no journal yet. `Err` is the line to print before exit 2.
pub(crate) fn read_state_with_home(
    storage_dir: Option<&Path>,
    project_root: Option<&Path>,
    allow_home_root: bool,
) -> Result<Option<State>, String> {
    let detected = crate::root_guard::resolve_project_root(project_root, allow_home_root)?;
    read_state_for(storage_dir, detected.as_deref())
}

pub(crate) fn read_state_for(
    storage_dir: Option<&Path>,
    detected: Option<&Path>,
) -> Result<Option<State>, String> {
    let storage = db::resolve_storage(storage_dir, detected);
    if !storage.join("coordination.jsonl").exists() {
        return Ok(None);
    }
    db::Store::open(&storage).map(|store| Some(store.state))
}

pub const PLAN_USAGE: &str = "usage: coordinationhub plan [--json] [--storage-dir DIR] [--project-root DIR] [--namespace NS]";

/// The readable form of a `plan_get` reply.
pub fn plan_text(plan: &Value) -> String {
    let line = |key: &str| {
        plan.get(key)
            .and_then(Value::as_str)
            .unwrap_or("(not set)")
            .to_string()
    };
    let mut out = format!(
        "Objective: {}\nNext step: {}\n",
        line("objective"),
        line("next_step")
    );
    let areas = plan
        .get("superseded")
        .and_then(Value::as_array)
        .unwrap_or(&[]);
    if areas.is_empty() {
        out.push_str("Superseded: none\n");
    }
    for area in areas {
        let text = |key: &str| {
            area.get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let paths: Vec<&str> = area
            .get("paths")
            .and_then(Value::as_array)
            .unwrap_or(&[])
            .iter()
            .filter_map(Value::as_str)
            .collect();
        out.push_str(&format!(
            "Superseded {}: {}; replaced by {} ({})\n",
            text("slug"),
            if paths.is_empty() {
                "no paths".to_string()
            } else {
                paths.join(", ")
            },
            text("replaced_by"),
            text("reason")
        ));
    }
    out.push_str(&format!("Plan stamp: {}\n", line("plan_stamp")));
    out
}

/// `coordinationhub plan [--json]`: the plan as `plan_get` gives it,
/// read-only. Exit 0, or 2 on bad arguments or an unreadable store.
pub fn plan_main(args: &[String]) -> i32 {
    let mut as_json = false;
    let mut allow_home = false;
    let mut storage: Option<std::path::PathBuf> = None;
    let mut project: Option<std::path::PathBuf> = None;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
            _ => (arg, None),
        };
        let needs_value = matches!(name, "--storage-dir" | "--project-root" | "--namespace");
        let value = if needs_value {
            match inline.or_else(|| {
                index += 1;
                args.get(index).cloned()
            }) {
                Some(value) => Some(value),
                None => {
                    eprintln!("{PLAN_USAGE}\ncoordinationhub plan: error: {name} needs a value");
                    return 2;
                }
            }
        } else {
            None
        };
        match name {
            "-h" | "--help" => {
                println!("{PLAN_USAGE}\n\nPrint the plan (objective, next step, superseded areas, plan stamp). Changes nothing.\n  -j, --json  the plan_get reply as JSON");
                return 0;
            }
            "-j" | "--json" => as_json = true,
            "--allow-home-root" => allow_home = true,
            "--storage-dir" => storage = value.map(Into::into),
            "--project-root" => project = value.map(Into::into),
            "--namespace" => {}
            other => {
                eprintln!(
                    "{PLAN_USAGE}\ncoordinationhub plan: error: unexpected argument {other:?}"
                );
                return 2;
            }
        }
        index += 1;
    }
    let state = match read_state_with_home(storage.as_deref(), project.as_deref(), allow_home) {
        Ok(state) => state.unwrap_or_default(),
        Err(err) => {
            eprintln!("Error: {err}");
            return 2;
        }
    };
    let plan = act_seal::plan_get(&state);
    if as_json {
        println!("{}", json::dumps_tight(&plan));
    } else {
        print!("{}", plan_text(&plan));
    }
    0
}

pub const SEALS_USAGE: &str = "usage: coordinationhub seals [--json] [--owner AGENT] [--state open|done|superseded] [--prefix P] [--limit N] [--storage-dir DIR] [--project-root DIR] [--namespace NS]";

const SEALS_HELP: &str = "List seals, newest first, as seal_ls does. Changes nothing.\n\n  -j, --json          the seal_ls reply as JSON\n  --owner AGENT       only seals owned by this agent\n  --state STATE       only seals in this state: open, done or superseded\n  --prefix P          only refs starting with P, e.g. file:src/ or libellus:\n  --limit N           most seals to list (default 200)\n  --storage-dir DIR   the store (default: as for every command)\n  --project-root DIR  the project root (default: as for every command)\n  --namespace NS      accepted for symmetry; no effect\n\nExit 0, or 2 on bad arguments or an unreadable store.";

/// The readable form of a `seal_ls` reply: one line per seal, then a count.
pub fn seals_text(reply: &Value) -> String {
    let rows = reply.get("seals").and_then(Value::as_array).unwrap_or(&[]);
    let mut out = String::new();
    for row in rows {
        let text = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or("");
        out.push_str(&format!(
            "{}  {}  {}  {}",
            text("ref"),
            text("state"),
            text("owner"),
            text("stamp")
        ));
        if let Some(by) = row.get("replaced_by").and_then(Value::as_str) {
            out.push_str(&format!("  -> {by}"));
        }
        out.push('\n');
    }
    let more = reply.get("more").and_then(Value::as_bool) == Some(true);
    match (rows.len(), more) {
        (0, _) => out.push_str("No seals\n"),
        (1, false) => out.push_str("1 seal\n"),
        (n, false) => out.push_str(&format!("{n} seals\n")),
        (n, true) => out.push_str(&format!("{n} seals (more match; raise --limit)\n")),
    }
    out
}

/// The `seal_ls` arguments and output choices `seals` was given.
#[derive(Debug, Default)]
pub struct SealsArgs {
    pub json: bool,
    pub allow_home_root: bool,
    pub filters: Vec<(&'static str, Value)>,
    pub storage: Option<std::path::PathBuf>,
    pub project: Option<std::path::PathBuf>,
}

/// Parses the arguments after `seals`. `Ok(None)` is `-h`/`--help`.
pub fn seals_parse(args: &[String]) -> Result<Option<SealsArgs>, String> {
    let mut out = SealsArgs::default();
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
            _ => (arg, None),
        };
        let mut value = |flag: &str| -> Result<String, String> {
            if let Some(value) = inline.clone() {
                return Ok(value);
            }
            index += 1;
            args.get(index)
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        let mut set = |key: &'static str, value: Value| {
            out.filters.retain(|(name, _)| *name != key);
            out.filters.push((key, value));
        };
        match name {
            "-h" | "--help" => return Ok(None),
            "-j" | "--json" => out.json = true,
            "--allow-home-root" => out.allow_home_root = true,
            "--owner" => set("owner", json::s(value("--owner")?)),
            "--prefix" => set("prefix", json::s(value("--prefix")?)),
            "--state" => {
                let state = value("--state")?;
                if !matches!(state.as_str(), "open" | "done" | "superseded") {
                    return Err(format!(
                        "--state must be one of open, done, superseded (got {state:?})"
                    ));
                }
                set("state", json::s(state));
            }
            "--limit" => {
                let text = value("--limit")?;
                match text.parse::<i64>() {
                    Ok(limit) if limit >= 1 => set("limit", json::i(limit)),
                    _ => {
                        return Err(format!(
                            "--limit must be a whole number, 1 or more (got {text:?})"
                        ))
                    }
                }
            }
            "--storage-dir" => out.storage = Some(value("--storage-dir")?.into()),
            "--project-root" => out.project = Some(value("--project-root")?.into()),
            "--namespace" => {
                value("--namespace")?;
            }
            other => return Err(format!("unexpected argument {other:?}")),
        }
        index += 1;
    }
    Ok(Some(out))
}

/// `coordinationhub seals [--json] [filters]`: the seals as `seal_ls`
/// lists them, read-only. Exit 0, or 2 on bad arguments or an unreadable
/// store.
pub fn seals_main(args: &[String]) -> i32 {
    let args = match seals_parse(args) {
        Ok(Some(args)) => args,
        Ok(None) => {
            println!("{SEALS_USAGE}\n\n{SEALS_HELP}");
            return 0;
        }
        Err(err) => {
            eprintln!("{SEALS_USAGE}\ncoordinationhub seals: error: {err}");
            return 2;
        }
    };
    let state = match read_state_with_home(
        args.storage.as_deref(),
        args.project.as_deref(),
        args.allow_home_root,
    ) {
        Ok(state) => state.unwrap_or_default(),
        Err(err) => {
            eprintln!("Error: {err}");
            return 2;
        }
    };
    let reply = match act_seal::seal_ls(&state, &json::obj(args.filters)) {
        Ok(reply) => reply,
        Err(err) => {
            eprintln!("{SEALS_USAGE}\ncoordinationhub seals: error: {err}");
            return 2;
        }
    };
    if args.json {
        println!("{}", json::dumps_tight(&reply));
    } else {
        print!("{}", seals_text(&reply));
    }
    0
}
