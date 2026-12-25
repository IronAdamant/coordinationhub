//! Additive CLI subcommands for wave safety: `coordinationhub validate-wave`
//! (read-only pairwise scope disjointness check) and `coordinationhub seam-defect`
//! (typed Contract 8 `SEAM_DEFECT_SIGNAL` alert with `reopen_count <= 1`).
//!
//! Dispatched before the 0.8.0 argparse parser in `cli::main`, like `gate`,
//! `plan`, and `seals`, so the recorded command lists and top-level help stay
//! unchanged.

use crate::act_lock;
use crate::engine::Engine;
use crate::gate;
use crate::json::{self, Value};
use std::io::Read;
use std::path::PathBuf;

pub const VALIDATE_WAVE_USAGE: &str = "usage: coordinationhub validate-wave [--agent AGENT=GLOB[,GLOB...]]... [--spec FILE] [--spec-json JSON] [--json] [--storage-dir DIR] [--project-root DIR] [--namespace NS]";

const VALIDATE_WAVE_HELP: &str = "Check pairwise-disjoint scope globs across a wave before dispatch. Changes nothing.\n\n  --agent AGENT=GLOB[,GLOB...]  candidate agent and comma-separated scope globs (repeatable)\n  --spec FILE                   JSON file (or - for stdin) holding [{agent_id, scope}] or {agents: [...]}\n  --spec-json JSON              inline JSON holding [{agent_id, scope}] or {agents: [...]}\n  -j, --json                    print the validate_wave reply as JSON\n  --storage-dir DIR             the store (used when no --agent/--spec is given)\n  --project-root DIR            the project root (anchors relative scope globs)\n  --namespace NS                accepted for symmetry; no effect\n\nAn agent with no scope may write anywhere, so it overlaps every other agent. With no agent to check (no store, no active agent) nothing passes.\n\nExit 0 disjoint, 1 overlap found or nothing to check, 2 bad arguments or unreadable input/store.";

pub const SEAM_DEFECT_USAGE: &str = "usage: coordinationhub seam-defect --seam-id ID --reporter AGENT --clause TEXT --evidence TEXT --delta TEXT --path GLOB [--path GLOB ...] [--wave WAVE] [--reopen-count N] [--json] [--storage-dir DIR] [--project-root DIR] [--namespace NS]";

const SEAM_DEFECT_HELP: &str = "Emit a typed SEAM_DEFECT_SIGNAL alert to root coordinator(s) with reopen_count <= 1.\n\n  --seam-id ID          seam slug (e.g. memory-arena-lease-v1)\n  --reporter AGENT      downstream agent reporting the defect (--reporter-agent, --agent-id)\n  --wave WAVE           optional reporter wave identifier (--reporter-wave)\n  --clause TEXT         conflicting contract clause (--conflicting-clause)\n  --evidence TEXT       empirical evidence (--empirical-evidence)\n  --delta TEXT          proposed contract delta (--proposed-contract-delta)\n  --path GLOB           affected path glob, repeatable (--affected-path, --affected-paths)\n  --reopen-count N      optional explicit reopen count (>= 1)\n  -j, --json            print the seam_defect reply as JSON\n  --storage-dir DIR     the store\n  --project-root DIR    the project root\n  --namespace NS        hub namespace\n\nExit 0 reopen allowed (REOPEN_UPSTREAM), 1 reopen cap exceeded (HALT_ESCALATE), 2 bad arguments or error.";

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

fn parse_agent_spec(raw: &str) -> Result<Value, String> {
    let Some((lhs, globs)) = raw.split_once('=') else {
        return Err(format!(
            "--agent {raw:?} must be AGENT[:ROLE]=GLOB[,GLOB...] (missing '=')"
        ));
    };
    let (agent, role) = match lhs.split_once(':') {
        Some((a, r)) => (a.trim(), Some(r.trim()).filter(|s| !s.is_empty())),
        None => (lhs.trim(), None),
    };
    if agent.is_empty() {
        return Err(format!("--agent {raw:?}: agent_id is empty"));
    }
    let scope: Vec<Value> = globs
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(json::s)
        .collect();
    if scope.is_empty() {
        return Err(format!(
            "--agent {raw:?}: at least one scope glob is required"
        ));
    }
    let mut pairs = vec![("agent_id", json::s(agent)), ("scope", json::arr(scope))];
    if let Some(r) = role {
        pairs.push(("role", json::s(r)));
    }
    Ok(json::obj(pairs))
}

fn parse_wave_json(raw: &str) -> Result<Vec<Value>, String> {
    let parsed = json::parse(raw).map_err(|err| format!("invalid wave JSON: {err}"))?;
    match parsed {
        Value::Array(items) => Ok(items),
        Value::Object(_) => match parsed.get("agents") {
            Some(Value::Array(items)) => Ok(items.clone()),
            _ => Err("wave JSON object must contain an \"agents\" array".into()),
        },
        other => Err(format!(
            "wave JSON must be an array or an object with \"agents\" (got {})",
            other.py_type_name()
        )),
    }
}

/// Entry for `coordinationhub validate-wave`.
pub fn validate_wave_main(args: &[String]) -> i32 {
    let mut as_json = false;
    let mut allow_home = false;
    let mut storage: Option<PathBuf> = None;
    let mut project: Option<PathBuf> = None;
    let mut upstream_wave: Option<String> = None;
    let mut seam_handoff: Option<String> = None;
    let mut candidates: Vec<Value> = Vec::new();
    let mut explicit = false;
    let mut index = 0;
    while index < args.len() {
        let (name, inline) = split_flag(&args[index]);
        match name {
            "-h" | "--help" => {
                println!("{VALIDATE_WAVE_USAGE}\n\n{VALIDATE_WAVE_HELP}");
                return 0;
            }
            "-j" | "--json" => as_json = true,
            "--allow-home-root" => allow_home = true,
            "--upstream-wave" => match take_val(args, &mut index, inline, "--upstream-wave") {
                Ok(v) => upstream_wave = Some(v),
                Err(err) => return fail_wave(&err),
            },
            "--seam-handoff" => match take_val(args, &mut index, inline, "--seam-handoff") {
                Ok(v) => seam_handoff = Some(v),
                Err(err) => return fail_wave(&err),
            },
            "--agent" => match take_val(args, &mut index, inline, "--agent")
                .and_then(|v| parse_agent_spec(&v))
            {
                Ok(entry) => {
                    explicit = true;
                    candidates.push(entry);
                }
                Err(err) => return fail_wave(&err),
            },
            "--spec" => {
                let path = match take_val(args, &mut index, inline, "--spec") {
                    Ok(v) => v,
                    Err(err) => return fail_wave(&err),
                };
                let text = if path == "-" {
                    let mut buf = String::new();
                    match std::io::stdin().read_to_string(&mut buf) {
                        Ok(_) => buf,
                        Err(err) => {
                            eprintln!("Error: cannot read stdin: {err}");
                            return 2;
                        }
                    }
                } else {
                    match crate::root_guard::read_text_file_safe(
                        &path,
                        4 * 1024 * 1024,
                        "wave spec",
                    ) {
                        Ok(text) => text,
                        Err(err) => {
                            eprintln!("Error: cannot read {path}: {err}");
                            return 2;
                        }
                    }
                };
                match parse_wave_json(&text) {
                    Ok(items) => {
                        explicit = true;
                        candidates.extend(items);
                    }
                    Err(err) => return fail_wave(&err),
                }
            }
            "--spec-json" => {
                let raw = match take_val(args, &mut index, inline, "--spec-json") {
                    Ok(v) => v,
                    Err(err) => return fail_wave(&err),
                };
                match parse_wave_json(&raw) {
                    Ok(items) => {
                        explicit = true;
                        candidates.extend(items);
                    }
                    Err(err) => return fail_wave(&err),
                }
            }
            "--storage-dir" => match take_val(args, &mut index, inline, "--storage-dir") {
                Ok(v) => storage = Some(v.into()),
                Err(err) => return fail_wave(&err),
            },
            "--project-root" => match take_val(args, &mut index, inline, "--project-root") {
                Ok(v) => project = Some(v.into()),
                Err(err) => return fail_wave(&err),
            },
            "--namespace" => {
                if let Err(err) = take_val(args, &mut index, inline, "--namespace") {
                    return fail_wave(&err);
                }
            }
            other => return fail_wave(&format!("unexpected argument {other:?}")),
        }
        index += 1;
    }

    let detected = match crate::root_guard::resolve_project_root(project.as_deref(), allow_home) {
        Ok(root) => root,
        Err(err) => {
            eprintln!("Error: {err}");
            return 2;
        }
    };
    let mut extra_pairs: Vec<(&'static str, Value)> = Vec::new();
    if let Some(u) = &upstream_wave {
        extra_pairs.push(("upstream_wave_id", json::s(u)));
    }
    if let Some(s) = &seam_handoff {
        extra_pairs.push(("seam_handoff_path", json::s(s)));
    }
    let reply = if explicit {
        extra_pairs.push(("agents", json::arr(candidates)));
        let payload = json::obj(extra_pairs);
        let state_opt = if upstream_wave.is_some() {
            let st_dir = crate::db::resolve_storage(storage.as_deref(), detected.as_deref());
            match gate::read_state_for(Some(&st_dir), detected.as_deref()) {
                Ok(st) => st,
                Err(err) => {
                    eprintln!("Error: {err}");
                    return 2;
                }
            }
        } else {
            None
        };
        match act_lock::wave_members_from_args(&payload) {
            Ok(members) => {
                let members = members.unwrap_or_default();
                let roles = act_lock::wave_roles_from_args(&payload);
                let base = act_lock::wave_verdict(&members, detected.as_deref(), None);
                act_lock::attach_wave_governance(
                    base,
                    &members,
                    &roles,
                    state_opt.as_ref(),
                    &payload,
                    detected.as_deref(),
                )
            }
            Err(err) => {
                eprintln!("{VALIDATE_WAVE_USAGE}\ncoordinationhub validate-wave: error: {err}");
                return 2;
            }
        }
    } else {
        let payload = json::obj(extra_pairs);
        let storage = crate::db::resolve_storage(storage.as_deref(), detected.as_deref());
        match gate::read_state_for(Some(&storage), detected.as_deref()) {
            Ok(Some(state)) => {
                let members = act_lock::wave_members_from_state(&state);
                let roles = act_lock::wave_roles_from_state(&state);
                if let Err(err) = act_lock::check_wave_size(&members) {
                    eprintln!("{VALIDATE_WAVE_USAGE}\ncoordinationhub validate-wave: error: {err}");
                    return 2;
                }
                let base = act_lock::wave_verdict(
                    &members,
                    detected.as_deref(),
                    Some(act_lock::NO_ACTIVE_AGENTS),
                );
                act_lock::attach_wave_governance(
                    base,
                    &members,
                    &roles,
                    Some(&state),
                    &payload,
                    detected.as_deref(),
                )
            }
            Ok(None) => {
                let why = format!(
                    "no store at {}, so no agent was checked and nothing is shown disjoint; pass the wave with --agent AGENT=GLOB or --spec FILE, or point --storage-dir at the store",
                    storage.display()
                );
                act_lock::wave_verdict(&[], detected.as_deref(), Some(&why))
            }
            Err(err) => {
                eprintln!("Error: {err}");
                return 2;
            }
        }
    };
    let valid = reply.get("valid").and_then(Value::as_bool) == Some(true);
    if as_json {
        println!("{}", json::dumps_tight(&reply));
    } else if valid {
        let count = reply
            .get("checked_agents")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        println!("valid: {count} agent(s), pairwise disjoint");
    } else if let Some(why) = reply.get("why_empty").and_then(Value::as_str) {
        println!("not checked: {why}");
    } else {
        let conflicts = reply
            .get("conflicts")
            .and_then(Value::as_array)
            .unwrap_or(&[]);
        for row in conflicts {
            let get = |k: &str| row.get(k).and_then(Value::as_str).unwrap_or("");
            println!(
                "conflict: {} ({}) overlaps {} ({})",
                get("agent_a"),
                get("scope_a"),
                get("agent_b"),
                get("scope_b")
            );
        }
        if let Some(total) = reply.get("conflicts_total").and_then(Value::as_i64) {
            println!(
                "({total} conflicts in all; the first {} are shown)",
                conflicts.len()
            );
        }
        if let Some(note) = reply.get("note").and_then(Value::as_str) {
            println!("{note}");
        }
    }
    if valid {
        0
    } else {
        1
    }
}

/// Entry for `coordinationhub seam-defect`.
pub fn seam_defect_main(args: &[String]) -> i32 {
    let mut as_json = false;
    let mut allow_home = false;
    let mut storage: Option<PathBuf> = None;
    let mut project: Option<PathBuf> = None;
    let mut namespace = "hub".to_string();
    let mut seam_id: Option<String> = None;
    let mut reporter: Option<String> = None;
    let mut wave: Option<String> = None;
    let mut clause: Option<String> = None;
    let mut evidence: Option<String> = None;
    let mut delta: Option<String> = None;
    let mut paths: Vec<String> = Vec::new();
    let mut reopen_count: Option<i64> = None;

    let mut index = 0;
    while index < args.len() {
        let (name, inline) = split_flag(&args[index]);
        match name {
            "-h" | "--help" => {
                println!("{SEAM_DEFECT_USAGE}\n\n{SEAM_DEFECT_HELP}");
                return 0;
            }
            "-j" | "--json" => as_json = true,
            "--allow-home-root" => allow_home = true,
            "--seam-id" => match take_val(args, &mut index, inline, "--seam-id") {
                Ok(v) => seam_id = Some(v),
                Err(err) => return fail_seam(&err),
            },
            "--reporter" | "--reporter-agent" | "--agent-id" => {
                match take_val(args, &mut index, inline, name) {
                    Ok(v) => reporter = Some(v),
                    Err(err) => return fail_seam(&err),
                }
            }
            "--wave" | "--reporter-wave" => match take_val(args, &mut index, inline, name) {
                Ok(v) => wave = Some(v),
                Err(err) => return fail_seam(&err),
            },
            "--clause" | "--conflicting-clause" => match take_val(args, &mut index, inline, name) {
                Ok(v) => clause = Some(v),
                Err(err) => return fail_seam(&err),
            },
            "--evidence" | "--empirical-evidence" => match take_val(args, &mut index, inline, name)
            {
                Ok(v) => evidence = Some(v),
                Err(err) => return fail_seam(&err),
            },
            "--delta" | "--proposed-contract-delta" => {
                match take_val(args, &mut index, inline, name) {
                    Ok(v) => delta = Some(v),
                    Err(err) => return fail_seam(&err),
                }
            }
            "--path" | "--affected-path" | "--affected-paths" => {
                match take_val(args, &mut index, inline, name) {
                    Ok(v) => paths.push(v),
                    Err(err) => return fail_seam(&err),
                }
            }
            "--reopen-count" => match take_val(args, &mut index, inline, "--reopen-count") {
                Ok(text) => match text.parse::<i64>() {
                    Ok(n) if n >= 1 => reopen_count = Some(n),
                    _ => {
                        return fail_seam(&format!(
                            "--reopen-count must be an integer >= 1 (got {text:?})"
                        ))
                    }
                },
                Err(err) => return fail_seam(&err),
            },
            "--storage-dir" => match take_val(args, &mut index, inline, "--storage-dir") {
                Ok(v) => storage = Some(v.into()),
                Err(err) => return fail_seam(&err),
            },
            "--project-root" => match take_val(args, &mut index, inline, "--project-root") {
                Ok(v) => project = Some(v.into()),
                Err(err) => return fail_seam(&err),
            },
            "--namespace" => match take_val(args, &mut index, inline, "--namespace") {
                Ok(v) => namespace = v,
                Err(err) => return fail_seam(&err),
            },
            other => return fail_seam(&format!("unexpected argument {other:?}")),
        }
        index += 1;
    }

    let Some(seam_id) = seam_id.filter(|s| !s.is_empty()) else {
        return fail_seam("--seam-id is required");
    };
    let Some(reporter) = reporter.filter(|s| !s.is_empty()) else {
        return fail_seam("--reporter is required");
    };
    let Some(clause) = clause.filter(|s| !s.is_empty()) else {
        return fail_seam("--clause is required");
    };
    let Some(evidence) = evidence.filter(|s| !s.is_empty()) else {
        return fail_seam("--evidence is required");
    };
    let Some(delta) = delta.filter(|s| !s.is_empty()) else {
        return fail_seam("--delta is required");
    };
    if paths.is_empty() {
        return fail_seam("at least one --path is required");
    }

    let mut pairs = vec![
        ("seam_id", json::s(seam_id)),
        ("reporter_agent", json::s(reporter)),
        ("conflicting_clause", json::s(clause)),
        ("empirical_evidence", json::s(evidence)),
        ("proposed_contract_delta", json::s(delta)),
        ("affected_paths", json::string_list(&paths)),
    ];
    if let Some(wave) = wave {
        pairs.push(("reporter_wave", json::s(wave)));
    }
    if let Some(count) = reopen_count {
        pairs.push(("reopen_count", json::i(count)));
    }
    let payload = json::obj(pairs);

    let mut engine = match Engine::open_with_options(
        storage.as_deref(),
        project.as_deref(),
        allow_home,
        &namespace,
    ) {
        Ok(engine) => engine,
        Err(err) => {
            eprintln!("Error: {err}");
            return 2;
        }
    };
    let reply = match engine.call_cli("seam_defect", &payload) {
        Ok(reply) => reply,
        Err(err) => return fail_seam(&err),
    };
    let allowed = reply.get("reopen_allowed").and_then(Value::as_bool) == Some(true);
    if as_json {
        println!("{}", json::dumps_tight(&reply));
    } else {
        let action = reply.get("action").and_then(Value::as_str).unwrap_or("");
        let seam = reply.get("seam_id").and_then(Value::as_str).unwrap_or("");
        let count = reply
            .get("reopen_count")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        println!("{action}: seam {seam} (reopen_count={count})");
        if let Some(err) = reply.get("error").and_then(Value::as_str) {
            println!("{err}");
        }
    }
    if allowed {
        0
    } else {
        1
    }
}

fn fail_wave(err: &str) -> i32 {
    eprintln!("{VALIDATE_WAVE_USAGE}\ncoordinationhub validate-wave: error: {err}");
    2
}

fn fail_seam(err: &str) -> i32 {
    eprintln!("{SEAM_DEFECT_USAGE}\ncoordinationhub seam-defect: error: {err}");
    2
}
