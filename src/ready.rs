//! `coordinationhub ready [--json]`: the one-line readiness the harness reads.
//! The hub has nothing to build, so it is always ready; the summary carries
//! the facts an agent or a lead acts on.

use crate::act_board;
use crate::act_identity;
use crate::db::{self, State};
use crate::groups::{EnvSwitches, Surface, GROUPS};
use crate::json::{self, Value};
use crate::names;
use crate::root_guard;
use crate::util;
use crate::velum::health::HealthState;
use std::path::{Path, PathBuf};

/// CLI commands that work whatever the MCP tool groups say (groups shape
/// only the MCP tool list), so a caller can rely on them.
pub const COMMANDS: &[&str] = &[
    "gate",
    "plan",
    "seals",
    "validate-wave",
    "seam-defect",
    "session-outcome",
    "check-scope-expansion",
    "wave-barrier",
    "ready",
    "hook",
];

/// What the MCP server would list for this project, run with the same
/// environment: `exposed` (tool count), `groups_on`, `groups_off` (each with
/// the one change that turns it on), `tools_off` (single tools hidden inside
/// a group that is on) and `warnings` about the agent-tools block. A bad
/// switch variable stops the server, so it is reported as `error`.
pub fn tools_report(
    switches: Result<EnvSwitches, String>,
    agents_md: Option<&str>,
    config_file: &str,
) -> Value {
    let switches = match switches {
        Ok(switches) => switches,
        Err(line) => {
            return json::obj(vec![
                ("exposed", json::i(0)),
                (
                    "error",
                    json::s(format!("the MCP server would not start: {line}")),
                ),
            ])
        }
    };
    let surface = Surface::resolve(&switches, agents_md);
    let mut on: Vec<String> = Vec::new();
    let mut groups_off: Vec<Value> = Vec::new();
    let mut tools_off: Vec<Value> = Vec::new();
    for (group, tools) in GROUPS {
        let hidden: Vec<&str> = tools
            .iter()
            .copied()
            .filter(|t| !surface.allows(t))
            .collect();
        if hidden.len() < tools.len() {
            on.push(group.to_string());
            for tool in hidden {
                tools_off.push(json::obj(vec![
                    ("tool", json::s(tool)),
                    ("group", json::s(*group)),
                    (
                        "enable",
                        json::s(surface.enable_hints(tool, config_file).join("; ")),
                    ),
                ]));
            }
            continue;
        }
        // One hint per distinct cause, so a group hidden by two keys names both.
        let mut hints: Vec<String> = Vec::new();
        for tool in &hidden {
            for hint in surface.enable_hints(tool, config_file) {
                if !hints.contains(&hint) {
                    hints.push(hint);
                }
            }
        }
        groups_off.push(json::obj(vec![
            ("group", json::s(*group)),
            ("enable", json::s(hints.join("; "))),
        ]));
    }
    let mut pairs = vec![
        ("exposed", json::i(surface.exposed() as i64)),
        ("groups_on", json::string_list(&on)),
        ("groups_off", json::arr(groups_off)),
        ("tools_off", json::arr(tools_off)),
    ];
    if !surface.warnings().is_empty() {
        pairs.push(("warnings", json::string_list(surface.warnings())));
    }
    json::obj(pairs)
}

/// The project root the MCP server would read AGENTS.md from: the flag,
/// then `COORDINATIONHUB_PROJECT_ROOT`, then the detected root, then the
/// current directory.
fn surface_root(project_root: Option<&Path>) -> PathBuf {
    let given = project_root.map(Path::to_path_buf).or_else(|| {
        std::env::var("COORDINATIONHUB_PROJECT_ROOT")
            .ok()
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    });
    let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
    given
        .map(|path| util::soft_resolve(&path))
        .or_else(|| util::detect_project_root(&cwd))
        .unwrap_or(cwd)
}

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

fn state_has_records(state: &State) -> bool {
    !(state.agents.is_empty()
        && state.locks.is_empty()
        && state.tasks.is_empty()
        && state.handoffs.is_empty()
        && state.seals.is_empty()
        && state.messages.is_empty()
        && state.claims.is_empty()
        && state.hub_events.is_empty())
}

/// The readiness object. `storage` is where the journal is (or would be).
/// Emits unambiguous 5-state `health` (`READY_EMPTY | READY | ERROR`) from
/// `velum::health::HealthState` alongside `ready` and `state`.
pub fn report(storage: &Path, state: Option<&State>) -> Value {
    let (health, state_name, text, fix) = match state {
        Some(state) if state_has_records(state) => {
            (HealthState::Ready, "ready", summary(state), Value::Null)
        }
        Some(state) => (
            HealthState::ReadyEmpty,
            "ready",
            summary(state),
            Value::Null,
        ),
        None => (
            HealthState::ReadyEmpty,
            "missing",
            "no store yet; the first register_agent creates it".to_string(),
            Value::Null,
        ),
    };
    let _ = storage;
    json::obj(vec![
        ("tool", json::s("hub")),
        ("version", json::s(crate::VERSION)),
        ("ready", json::b(health.is_ready())),
        ("health", json::s(health.as_str())),
        ("state", json::s(state_name)),
        ("summary", json::s(names::prefixed(&text, &names::prefix()))),
        ("fix", fix),
    ])
}

/// Runs `ready`: prints one line and returns the exit code (0 even when the
/// store does not exist yet; 1 when the store cannot be read, env switches
/// are invalid, or `$HOME`/filesystem root is refused).
pub fn run(
    storage_dir: Option<&Path>,
    project_root: Option<&Path>,
    namespace: &str,
    as_json: bool,
) -> i32 {
    run_with_options(storage_dir, project_root, false, namespace, as_json)
}

pub fn run_with_options(
    storage_dir: Option<&Path>,
    project_root: Option<&Path>,
    allow_home_root: bool,
    namespace: &str,
    as_json: bool,
) -> i32 {
    let env_root = std::env::var("COORDINATIONHUB_PROJECT_ROOT")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let effective_root = project_root.or(env_root.as_deref());
    let detected = match root_guard::resolve_project_root(effective_root, allow_home_root) {
        Ok(root) => root,
        Err(err) => {
            let err_obj = json::obj(vec![
                ("tool", json::s("hub")),
                ("version", json::s(crate::VERSION)),
                ("ready", json::b(false)),
                ("health", json::s(HealthState::Error.as_str())),
                ("state", json::s("error")),
                ("summary", json::s(&err)),
                (
                    "fix",
                    json::s("pass a git repository --project-root or --allow-home-root"),
                ),
            ]);
            if as_json {
                println!("{}", json::dumps_tight(&err_obj));
            } else {
                eprintln!("not ready: {err}");
            }
            return 1;
        }
    };
    let storage = db::resolve_storage(storage_dir, detected.as_deref());
    let mut value = if storage.join("coordination.jsonl").exists() {
        match crate::Engine::open_with_options(
            storage_dir,
            detected.as_deref(),
            allow_home_root,
            namespace,
        ) {
            Ok(mut engine) => {
                let _ = engine.store.begin();
                let value = report(&storage, Some(&engine.store.state));
                engine.store.end();
                value
            }
            Err(err) => {
                let err_obj = json::obj(vec![
                    ("tool", json::s("hub")),
                    ("version", json::s(crate::VERSION)),
                    ("ready", json::b(false)),
                    ("health", json::s(HealthState::Error.as_str())),
                    ("state", json::s("error")),
                    ("summary", json::s(&err)),
                    (
                        "fix",
                        json::s("run coordinationhub doctor to inspect the store"),
                    ),
                ]);
                if as_json {
                    println!("{}", json::dumps_tight(&err_obj));
                } else {
                    eprintln!("Error: {err}");
                }
                return 1;
            }
        }
    } else {
        report(&storage, None)
    };
    let config_path = crate::mcp::config_path(&surface_root(detected.as_deref()));
    let config_file = config_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("AGENTS.md");
    let agents_md = std::fs::read_to_string(&config_path).ok();
    let switches = EnvSwitches::from_env();
    let env_err = switches.as_ref().err().cloned();
    let tools = tools_report(switches, agents_md.as_deref(), config_file);
    if let Value::Object(pairs) = &mut value {
        if let Some(err) = &env_err {
            for (k, v) in pairs.iter_mut() {
                if k == "ready" {
                    *v = json::b(false);
                } else if k == "health" {
                    *v = json::s(HealthState::Error.as_str());
                } else if k == "state" {
                    *v = json::s("error");
                } else if k == "fix" {
                    *v = json::s(err);
                }
            }
        }
        pairs.push(("tools".to_string(), tools));
        let commands = COMMANDS.iter().map(|name| json::s(*name)).collect();
        pairs.push(("commands".to_string(), json::arr(commands)));
    }
    if as_json {
        println!("{}", json::dumps_tight(&value));
    } else if let Some(err) = &env_err {
        println!("not ready: {err}");
    } else {
        println!(
            "{}",
            value.get("summary").and_then(Value::as_str).unwrap_or("")
        );
    }
    if env_err.is_some() {
        1
    } else {
        0
    }
}
