//! Additive CLI subcommands for Ideas 1.10, 1.11, and 1.12:
//! - `coordinationhub session-outcome`: Zero-Reuse Ratchet & generational cap
//! - `coordinationhub check-scope-expansion`: atomic `free|colliding|protected` check
//! - `coordinationhub wave-barrier`: 2-Phase Atomic `KEEP` Curation Barrier
//!
//! Dispatched before the 0.8.0 argparse parser in `cli::main` so top-level
//! `--help` and argparse goldens remain completely unchanged.

use crate::engine::Engine;
use crate::json::{self, Value};
use crate::root_guard;
use std::path::PathBuf;

pub const SESSION_OUTCOME_USAGE: &str = "usage: coordinationhub session-outcome [--action record|check_resume|check_generation|get|list] [--agent-id ID] [--outcome STATUS] [--wave-id WAVE] [--generation N] [--surgical-round N] [--conversation-id ID] [--scope-fingerprint FP] [--reason TEXT] [--json] [--storage-dir DIR] [--project-root DIR] [--allow-home-root] [--namespace NS]";

pub const SCOPE_EXPANSION_USAGE: &str = "usage: coordinationhub check-scope-expansion --wave-id WAVE --path PATH [--path PATH ...] [--agent-id ID] [--apply] [--json] [--storage-dir DIR] [--project-root DIR] [--allow-home-root] [--namespace NS]";

pub const WAVE_BARRIER_USAGE: &str = "usage: coordinationhub wave-barrier --action open|mark_verified|commit_pause|advance_head|close|abort_pause|status [--wave-id WAVE] [--commit-sha SHA] [--upstream-wave WAVE] [--seam-handoff PATH] [--write-set GLOB] [--agent ID] [--reason TEXT] [--operator-confirmed] [--json] [--storage-dir DIR] [--project-root DIR] [--allow-home-root] [--namespace NS]";

fn split_flag(arg: &str) -> (&str, Option<String>) {
    match arg.split_once('=') {
        Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
        _ => (arg, None),
    }
}

fn take_val(
    args: &[String],
    index: &mut usize,
    inline: Option<String>,
    flag: &str,
) -> Result<String, String> {
    if let Some(value) = inline {
        return Ok(value);
    }
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("{flag} needs a value"))
}

fn parse_bool_flag(raw: &str, flag: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(format!("{flag} expects true|false (got {raw:?})")),
    }
}

fn open_checked(
    storage: Option<PathBuf>,
    project: Option<PathBuf>,
    allow_home_root: bool,
    namespace: &str,
) -> Result<Engine, String> {
    let resolved = root_guard::resolve_project_root(project.as_deref(), allow_home_root)?;
    Engine::open_with_options(
        storage.as_deref(),
        resolved.as_deref(),
        allow_home_root,
        namespace,
    )
}

/// Entry for `coordinationhub session-outcome`.
pub fn session_outcome_main(args: &[String]) -> i32 {
    let mut action = "record".to_string();
    let mut as_json = false;
    let mut allow_home = false;
    let mut storage: Option<PathBuf> = None;
    let mut project: Option<PathBuf> = None;
    let mut namespace = "hub".to_string();
    let mut pairs: Vec<(&'static str, Value)> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let (name, inline) = split_flag(&args[i]);
        match name {
            "-h" | "--help" => {
                println!("{SESSION_OUTCOME_USAGE}");
                return 0;
            }
            "-j" | "--json" => as_json = true,
            "--allow-home-root" => allow_home = true,
            "--action" => match take_val(args, &mut i, inline, "--action") {
                Ok(v) => action = v,
                Err(e) => return fail(SESSION_OUTCOME_USAGE, "session-outcome", &e),
            },
            "--agent-id" => match take_val(args, &mut i, inline, "--agent-id") {
                Ok(v) => pairs.push(("agent_id", json::s(v))),
                Err(e) => return fail(SESSION_OUTCOME_USAGE, "session-outcome", &e),
            },
            "--conversation-id" => match take_val(args, &mut i, inline, "--conversation-id") {
                Ok(v) => pairs.push(("conversation_id", json::s(v))),
                Err(e) => return fail(SESSION_OUTCOME_USAGE, "session-outcome", &e),
            },
            "--outcome" => match take_val(args, &mut i, inline, "--outcome") {
                Ok(v) => pairs.push(("outcome", json::s(v))),
                Err(e) => return fail(SESSION_OUTCOME_USAGE, "session-outcome", &e),
            },
            "--wave-id" => match take_val(args, &mut i, inline, "--wave-id") {
                Ok(v) => pairs.push(("wave_id", json::s(v))),
                Err(e) => return fail(SESSION_OUTCOME_USAGE, "session-outcome", &e),
            },
            "--generation" => match take_val(args, &mut i, inline, "--generation").and_then(|v| {
                v.parse::<i64>()
                    .map_err(|_| format!("invalid integer {v:?}"))
            }) {
                Ok(n) => pairs.push(("generation", json::i(n))),
                Err(e) => return fail(SESSION_OUTCOME_USAGE, "session-outcome", &e),
            },
            "--surgical-round" => {
                match take_val(args, &mut i, inline, "--surgical-round").and_then(|v| {
                    v.parse::<i64>()
                        .map_err(|_| format!("invalid integer {v:?}"))
                }) {
                    Ok(n) => pairs.push(("surgical_round", json::i(n))),
                    Err(e) => return fail(SESSION_OUTCOME_USAGE, "session-outcome", &e),
                }
            }
            "--scope-fingerprint" => match take_val(args, &mut i, inline, "--scope-fingerprint") {
                Ok(v) => pairs.push(("scope_fingerprint", json::s(v))),
                Err(e) => return fail(SESSION_OUTCOME_USAGE, "session-outcome", &e),
            },
            "--reason" => match take_val(args, &mut i, inline, "--reason") {
                Ok(v) => pairs.push(("reason", json::s(v))),
                Err(e) => return fail(SESSION_OUTCOME_USAGE, "session-outcome", &e),
            },
            "--disk-state-advanced" => {
                match take_val(args, &mut i, inline, name).and_then(|v| parse_bool_flag(&v, name)) {
                    Ok(b) => pairs.push(("disk_state_advanced", json::b(b))),
                    Err(e) => return fail(SESSION_OUTCOME_USAGE, "session-outcome", &e),
                }
            }
            "--hypothesis-falsified" => {
                match take_val(args, &mut i, inline, name).and_then(|v| parse_bool_flag(&v, name)) {
                    Ok(b) => pairs.push(("hypothesis_falsified", json::b(b))),
                    Err(e) => return fail(SESSION_OUTCOME_USAGE, "session-outcome", &e),
                }
            }
            "--next-move-different" => {
                match take_val(args, &mut i, inline, name).and_then(|v| parse_bool_flag(&v, name)) {
                    Ok(b) => pairs.push(("next_move_structurally_different", json::b(b))),
                    Err(e) => return fail(SESSION_OUTCOME_USAGE, "session-outcome", &e),
                }
            }
            "--storage-dir" => match take_val(args, &mut i, inline, "--storage-dir") {
                Ok(v) => storage = Some(v.into()),
                Err(e) => return fail(SESSION_OUTCOME_USAGE, "session-outcome", &e),
            },
            "--project-root" => match take_val(args, &mut i, inline, "--project-root") {
                Ok(v) => project = Some(v.into()),
                Err(e) => return fail(SESSION_OUTCOME_USAGE, "session-outcome", &e),
            },
            "--namespace" => match take_val(args, &mut i, inline, "--namespace") {
                Ok(v) => namespace = v,
                Err(e) => return fail(SESSION_OUTCOME_USAGE, "session-outcome", &e),
            },
            other => {
                return fail(
                    SESSION_OUTCOME_USAGE,
                    "session-outcome",
                    &format!("unexpected argument {other:?}"),
                )
            }
        }
        i += 1;
    }

    pairs.push(("action", json::s(&action)));
    let payload = json::obj(pairs);
    let mut engine = match open_checked(storage, project, allow_home, &namespace) {
        Ok(e) => e,
        Err(err) => {
            eprintln!("Error: {err}");
            return 2;
        }
    };
    let reply = match engine.call_cli("session_outcome", &payload) {
        Ok(r) => r,
        Err(err) => return fail(SESSION_OUTCOME_USAGE, "session-outcome", &err),
    };
    if as_json {
        println!("{}", json::dumps_tight(&reply));
    } else {
        println!("{}", json::dumps(&reply));
    }
    let blocked = reply.get("allowed").and_then(Value::as_bool) == Some(false);
    if blocked {
        1
    } else {
        0
    }
}

/// Entry for `coordinationhub check-scope-expansion`.
pub fn check_scope_expansion_main(args: &[String]) -> i32 {
    let mut as_json = false;
    let mut allow_home = false;
    let mut apply = false;
    let mut storage: Option<PathBuf> = None;
    let mut project: Option<PathBuf> = None;
    let mut namespace = "hub".to_string();
    let mut wave_id: Option<String> = None;
    let mut agent_id: Option<String> = None;
    let mut paths: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let (name, inline) = split_flag(&args[i]);
        match name {
            "-h" | "--help" => {
                println!("{SCOPE_EXPANSION_USAGE}");
                return 0;
            }
            "-j" | "--json" => as_json = true,
            "--allow-home-root" => allow_home = true,
            "--apply" => apply = true,
            "--wave-id" => match take_val(args, &mut i, inline, "--wave-id") {
                Ok(v) => wave_id = Some(v),
                Err(e) => return fail(SCOPE_EXPANSION_USAGE, "check-scope-expansion", &e),
            },
            "--agent-id" => match take_val(args, &mut i, inline, "--agent-id") {
                Ok(v) => agent_id = Some(v),
                Err(e) => return fail(SCOPE_EXPANSION_USAGE, "check-scope-expansion", &e),
            },
            "--path" => match take_val(args, &mut i, inline, "--path") {
                Ok(v) => paths.push(v),
                Err(e) => return fail(SCOPE_EXPANSION_USAGE, "check-scope-expansion", &e),
            },
            "--storage-dir" => match take_val(args, &mut i, inline, "--storage-dir") {
                Ok(v) => storage = Some(v.into()),
                Err(e) => return fail(SCOPE_EXPANSION_USAGE, "check-scope-expansion", &e),
            },
            "--project-root" => match take_val(args, &mut i, inline, "--project-root") {
                Ok(v) => project = Some(v.into()),
                Err(e) => return fail(SCOPE_EXPANSION_USAGE, "check-scope-expansion", &e),
            },
            "--namespace" => match take_val(args, &mut i, inline, "--namespace") {
                Ok(v) => namespace = v,
                Err(e) => return fail(SCOPE_EXPANSION_USAGE, "check-scope-expansion", &e),
            },
            other => {
                return fail(
                    SCOPE_EXPANSION_USAGE,
                    "check-scope-expansion",
                    &format!("unexpected argument {other:?}"),
                )
            }
        }
        i += 1;
    }

    let Some(wave_id) = wave_id.filter(|s| !s.is_empty()) else {
        return fail(
            SCOPE_EXPANSION_USAGE,
            "check-scope-expansion",
            "--wave-id is required",
        );
    };
    if paths.is_empty() {
        return fail(
            SCOPE_EXPANSION_USAGE,
            "check-scope-expansion",
            "at least one --path is required",
        );
    }
    let mut pairs = vec![
        ("wave_id", json::s(wave_id)),
        ("paths", json::string_list(&paths)),
        ("apply", json::b(apply)),
    ];
    if let Some(a) = agent_id {
        pairs.push(("agent_id", json::s(a)));
    }
    let payload = json::obj(pairs);
    let mut engine = match open_checked(storage, project, allow_home, &namespace) {
        Ok(e) => e,
        Err(err) => {
            eprintln!("Error: {err}");
            return 2;
        }
    };
    let reply = match engine.call_cli("check_scope_expansion", &payload) {
        Ok(r) => r,
        Err(err) => return fail(SCOPE_EXPANSION_USAGE, "check-scope-expansion", &err),
    };
    let status = reply.get("status").and_then(Value::as_str).unwrap_or("");
    if as_json {
        println!("{}", json::dumps_tight(&reply));
    } else {
        println!("{status}");
    }
    if status == "free" {
        0
    } else {
        1
    }
}

/// Entry for `coordinationhub wave-barrier`.
pub fn wave_barrier_main(args: &[String]) -> i32 {
    let mut as_json = false;
    let mut allow_home = false;
    let mut storage: Option<PathBuf> = None;
    let mut project: Option<PathBuf> = None;
    let mut namespace = "hub".to_string();
    let mut action = "status".to_string();
    let mut write_set: Vec<String> = Vec::new();
    let mut agents: Vec<String> = Vec::new();
    let mut pairs: Vec<(&'static str, Value)> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let (name, inline) = split_flag(&args[i]);
        match name {
            "-h" | "--help" => {
                println!("{WAVE_BARRIER_USAGE}");
                return 0;
            }
            "-j" | "--json" => as_json = true,
            "--allow-home-root" => allow_home = true,
            "--operator-confirmed" => pairs.push(("operator_confirmed", json::b(true))),
            "--action" => match take_val(args, &mut i, inline, "--action") {
                Ok(v) => action = v,
                Err(e) => return fail(WAVE_BARRIER_USAGE, "wave-barrier", &e),
            },
            "--wave-id" => match take_val(args, &mut i, inline, "--wave-id") {
                Ok(v) => pairs.push(("wave_id", json::s(v))),
                Err(e) => return fail(WAVE_BARRIER_USAGE, "wave-barrier", &e),
            },
            "--commit-sha" => match take_val(args, &mut i, inline, "--commit-sha") {
                Ok(v) => pairs.push(("commit_sha", json::s(v))),
                Err(e) => return fail(WAVE_BARRIER_USAGE, "wave-barrier", &e),
            },
            "--upstream-wave" => match take_val(args, &mut i, inline, "--upstream-wave") {
                Ok(v) => pairs.push(("upstream_wave_id", json::s(v))),
                Err(e) => return fail(WAVE_BARRIER_USAGE, "wave-barrier", &e),
            },
            "--seam-handoff" => match take_val(args, &mut i, inline, "--seam-handoff") {
                Ok(v) => pairs.push(("seam_handoff_path", json::s(v))),
                Err(e) => return fail(WAVE_BARRIER_USAGE, "wave-barrier", &e),
            },
            "--write-set" => match take_val(args, &mut i, inline, "--write-set") {
                Ok(v) => write_set.push(v),
                Err(e) => return fail(WAVE_BARRIER_USAGE, "wave-barrier", &e),
            },
            "--agent" => match take_val(args, &mut i, inline, "--agent") {
                Ok(v) => agents.push(v),
                Err(e) => return fail(WAVE_BARRIER_USAGE, "wave-barrier", &e),
            },
            "--reason" => match take_val(args, &mut i, inline, "--reason") {
                Ok(v) => pairs.push(("reason", json::s(v))),
                Err(e) => return fail(WAVE_BARRIER_USAGE, "wave-barrier", &e),
            },
            "--expected-head" => match take_val(args, &mut i, inline, "--expected-head") {
                Ok(v) => pairs.push(("expected_head", json::s(v))),
                Err(e) => return fail(WAVE_BARRIER_USAGE, "wave-barrier", &e),
            },
            "--commit-msg-file" => match take_val(args, &mut i, inline, "--commit-msg-file") {
                Ok(v) => pairs.push(("commit_msg_file", json::s(v))),
                Err(e) => return fail(WAVE_BARRIER_USAGE, "wave-barrier", &e),
            },
            "--generation" => match take_val(args, &mut i, inline, "--generation").and_then(|v| {
                v.parse::<i64>()
                    .map_err(|_| format!("invalid integer {v:?}"))
            }) {
                Ok(n) => pairs.push(("generation", json::i(n))),
                Err(e) => return fail(WAVE_BARRIER_USAGE, "wave-barrier", &e),
            },
            "--surgical-round" => {
                match take_val(args, &mut i, inline, "--surgical-round").and_then(|v| {
                    v.parse::<i64>()
                        .map_err(|_| format!("invalid integer {v:?}"))
                }) {
                    Ok(n) => pairs.push(("surgical_round", json::i(n))),
                    Err(e) => return fail(WAVE_BARRIER_USAGE, "wave-barrier", &e),
                }
            }
            "--storage-dir" => match take_val(args, &mut i, inline, "--storage-dir") {
                Ok(v) => storage = Some(v.into()),
                Err(e) => return fail(WAVE_BARRIER_USAGE, "wave-barrier", &e),
            },
            "--project-root" => match take_val(args, &mut i, inline, "--project-root") {
                Ok(v) => project = Some(v.into()),
                Err(e) => return fail(WAVE_BARRIER_USAGE, "wave-barrier", &e),
            },
            "--namespace" => match take_val(args, &mut i, inline, "--namespace") {
                Ok(v) => namespace = v,
                Err(e) => return fail(WAVE_BARRIER_USAGE, "wave-barrier", &e),
            },
            other => {
                return fail(
                    WAVE_BARRIER_USAGE,
                    "wave-barrier",
                    &format!("unexpected argument {other:?}"),
                )
            }
        }
        i += 1;
    }

    pairs.push(("action", json::s(&action)));
    if !write_set.is_empty() {
        pairs.push(("write_set", json::string_list(&write_set)));
    }
    if !agents.is_empty() {
        pairs.push(("agents", json::string_list(&agents)));
    }
    let payload = json::obj(pairs);
    let mut engine = match open_checked(storage, project, allow_home, &namespace) {
        Ok(e) => e,
        Err(err) => {
            eprintln!("Error: {err}");
            return 2;
        }
    };
    let reply = match engine.call_cli("wave_barrier", &payload) {
        Ok(r) => r,
        Err(err) => return fail(WAVE_BARRIER_USAGE, "wave-barrier", &err),
    };
    if as_json {
        println!("{}", json::dumps_tight(&reply));
    } else {
        println!("{}", json::dumps(&reply));
    }
    let failed = reply.get("opened").and_then(Value::as_bool) == Some(false)
        || reply.get("aborted").and_then(Value::as_bool) == Some(false);
    if failed {
        1
    } else {
        0
    }
}

fn fail(usage: &str, sub: &str, err: &str) -> i32 {
    eprintln!("{usage}\ncoordinationhub {sub}: error: {err}");
    2
}
