//! Idea 1.11: Atomic `check_scope_expansion(wave_id, paths)` returning
//! `free | colliding | protected | blocked` with strict repository confinement,
//! `.git`/`.sigillum` glob protection, `WAVE_VERIFIED` barrier enforcement, and
//! non-`OPEN` wave immutability.

use crate::act_lock::{self, globs_overlap};
use crate::act_seal;
use crate::db::State;
use crate::json::{self, Value};
use crate::util;
use crate::wave_barrier::{load_waves, WavePhase, WAVE_BARRIER_TOPIC};
use std::path::Path;

fn spec_lock_paths(project_root: Option<&Path>) -> Vec<String> {
    let Some(root) = project_root else {
        return Vec::new();
    };
    let manifest = root.join(".sigillum").join("spec-lock.manifest");
    let Ok(text) = std::fs::read_to_string(&manifest) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once("  ").map(|(_, p)| p.trim()))
        .filter(|p| !p.is_empty())
        .map(|p| util::normalize_path(p, Some(root)))
        .collect()
}

pub(crate) fn is_builtin_protected(norm: &str, project_root: Option<&Path>) -> bool {
    let low = norm.replace('\\', "/").to_ascii_lowercase();
    let t = low.trim_start_matches("./").trim_start_matches('/');
    let segs: Vec<&str> = t
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .map(|seg| {
            let base = seg.split(':').next().unwrap_or(seg);
            base.trim_end_matches(['.', ' '])
        })
        .collect();
    if segs.iter().any(|s| *s == ".sigillum" || *s == ".git") {
        return true;
    }
    if segs
        .windows(2)
        .any(|w| w[0] == ".config" && w[1] == "sigillum")
    {
        return true;
    }
    let cleaned = segs.join("/");
    [".git", ".git/**", ".sigillum", ".sigillum/**"]
        .iter()
        .any(|pat| {
            globs_overlap(pat, t, None)
                || globs_overlap(pat, &cleaned, None)
                || globs_overlap(pat, norm, project_root)
        })
}

pub(crate) fn confine_scope_entry(project_root: Option<&Path>, raw: &str) -> Result<(), String> {
    crate::root_guard::reject_unsafe_file_path(raw)?;
    // Reject NTFS trailing dots/spaces and alternate data streams on every
    // path segment of the untrimmed raw path before glob/confinement handling.
    let p = Path::new(raw);
    for comp in p.components() {
        match comp {
            std::path::Component::ParentDir => {
                return Err(format!("path {raw:?} escapes repository via '..'"));
            }
            std::path::Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.ends_with('.') || s.ends_with(' ') || s.contains(':') {
                    return Err(format!(
                        "path {raw:?} contains disallowed trailing dot/space or ADS in segment {s:?}"
                    ));
                }
            }
            _ => {}
        }
    }
    let trimmed = raw.trim();
    let has_glob = trimmed.contains('*') || trimmed.contains('?') || trimmed.contains('[');
    if !has_glob {
        crate::root_guard::confine_repo_path(project_root, trimmed).map(|_| ())
    } else {
        let prefix: String = trimmed
            .split(['/', '\\'])
            .take_while(|seg| !seg.contains('*') && !seg.contains('?') && !seg.contains('['))
            .collect::<Vec<_>>()
            .join("/");
        let start_dir = if !prefix.is_empty() {
            Some(crate::root_guard::confine_repo_path(project_root, &prefix)?)
        } else if trimmed.starts_with('/')
            || trimmed.starts_with('\\')
            || matches!(
                Path::new(trimmed).components().next(),
                Some(std::path::Component::Prefix(_))
            )
        {
            return Err(format!(
                "root-relative or drive-prefixed glob {raw:?} rejected outside project_root"
            ));
        } else {
            project_root.map(Path::to_path_buf)
        };
        if let (Some(root), Some(dir)) = (project_root, start_dir) {
            let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
            let rest_segs: Vec<&str> = trimmed
                .split(['/', '\\'])
                .filter(|s| !s.is_empty() && *s != ".")
                .skip_while(|s| !s.contains('*') && !s.contains('?') && !s.contains('['))
                .collect();
            let mut budget = 4096_usize;
            crate::root_guard::check_glob_symlink_escape(
                &dir,
                &canon_root,
                &rest_segs,
                raw,
                &mut budget,
            )?;
        }
        Ok(())
    }
}

/// Validate raw and normalized scope entries against repository confinement,
/// superseded plan areas, built-in protected boundaries (`.git`/`.sigillum`,
/// including NTFS trailing dots/spaces/ADS), `.sigillum/spec-lock.manifest`,
/// and caller-supplied `extra_protected` globs.
pub(crate) fn find_protected_scope_hits(
    state: &State,
    raw_paths: &[String],
    norm_paths: &[String],
    extra_protected: &[String],
    project_root: Option<&Path>,
) -> Vec<Value> {
    let spec_locked = spec_lock_paths(project_root);
    let mut protected_hits = Vec::new();
    for (raw_p, path) in raw_paths.iter().zip(norm_paths) {
        if let Err(err) = confine_scope_entry(project_root, raw_p) {
            let reason = if !raw_p.contains("..") && is_builtin_protected(raw_p, project_root) {
                "protected_boundary"
            } else {
                "outside_project_root"
            };
            protected_hits.push(json::obj(vec![
                ("path", json::s(raw_p)),
                ("reason", json::s(reason)),
                ("detail", json::s(err)),
            ]));
            continue;
        }
        if let Some(area) = act_seal::superseded_for(state, path) {
            protected_hits.push(json::obj(vec![
                ("path", json::s(path)),
                ("reason", json::s("superseded_plan_area")),
                ("detail", json::s(act_seal::paused_text(area))),
            ]));
            continue;
        }
        if is_builtin_protected(raw_p, project_root)
            || is_builtin_protected(path, project_root)
            || spec_locked
                .iter()
                .any(|l| globs_overlap(l, path, project_root))
            || extra_protected
                .iter()
                .any(|g| globs_overlap(g, path, project_root))
        {
            protected_hits.push(json::obj(vec![
                ("path", json::s(path)),
                ("reason", json::s("protected_boundary")),
                (
                    "detail",
                    json::s("path hits protected spec-lock/sigillum/git boundary"),
                ),
            ]));
        }
    }
    protected_hits
}

/// Idea 1.11: Atomic `check_scope_expansion(wave_id, paths)` returning
/// `free | colliding | protected` (with `owner_wave` on collision) or
/// `blocked` when `apply: true` hits an active barrier or non-`OPEN` wave.
pub fn check_scope_expansion(
    state: &mut State,
    args: &Value,
    project_root: Option<&Path>,
) -> Result<Value, String> {
    const TOOL: &str = "check_scope_expansion";
    let wave_id = match args.get("wave_id").and_then(Value::as_str) {
        Some(s) if !s.is_empty() => s,
        _ => return Err(format!("{TOOL}: wave_id is required")),
    };
    let raw_paths = match args.get("paths") {
        Some(Value::Array(items)) if !items.is_empty() => items,
        _ => return Err(format!("{TOOL}: paths must be a non-empty list of paths")),
    };
    let mut raw_checked = Vec::with_capacity(raw_paths.len());
    let mut paths = Vec::with_capacity(raw_paths.len());
    for (idx, item) in raw_paths.iter().enumerate() {
        let Some(p) = item.as_str().filter(|s| !s.trim().is_empty()) else {
            return Err(format!("{TOOL}: paths[{idx}] must be a non-empty string"));
        };
        raw_checked.push(p.to_string());
        paths.push(util::normalize_path(p, project_root));
    }
    let apply = args.get("apply").and_then(Value::as_bool).unwrap_or(false);
    let agent_id = args
        .get("agent_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let extra_protected: Vec<String> = args
        .get("protected_paths")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let protected_hits =
        find_protected_scope_hits(state, &raw_checked, &paths, &extra_protected, project_root);
    if !protected_hits.is_empty() {
        return Ok(json::obj(vec![
            ("wave_id", json::s(wave_id)),
            ("status", json::s("protected")),
            ("paths", json::string_list(&paths)),
            ("protected_paths", json::arr(protected_hits)),
            ("applied", json::b(false)),
        ]));
    }

    let waves = load_waves(state);
    let role_for = |aid: &str| {
        state
            .responsibilities
            .iter()
            .find(|r| r.agent_id == aid)
            .and_then(|r| r.role.clone())
    };
    let explicit_role = args
        .get("role")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut role_members: Vec<(String, Option<String>, Vec<String>)> = Vec::new();
    let wave_ws = waves
        .get(wave_id)
        .map(|w| w.write_set.clone())
        .unwrap_or_default();
    if let Some(aid) = agent_id {
        let mut combined = act_lock::agent_scope(state, aid);
        if waves
            .get(wave_id)
            .is_some_and(|w| w.agents.len() <= 1 && (w.agents.is_empty() || w.agents[0] == aid))
        {
            combined.extend(wave_ws.iter().cloned());
        }
        combined.extend(paths.iter().cloned());
        role_members.push((
            aid.to_string(),
            explicit_role.clone().or_else(|| role_for(aid)),
            combined,
        ));
    } else if let Some(w) = waves.get(wave_id) {
        if w.agents.is_empty() {
            let mut combined = wave_ws.clone();
            combined.extend(paths.iter().cloned());
            role_members.push((wave_id.to_string(), explicit_role.clone(), combined));
        } else {
            for aid in &w.agents {
                let mut combined = act_lock::agent_scope(state, aid);
                if w.agents.len() == 1 {
                    combined.extend(wave_ws.iter().cloned());
                }
                combined.extend(paths.iter().cloned());
                role_members.push((
                    aid.clone(),
                    explicit_role.clone().or_else(|| role_for(aid)),
                    combined,
                ));
            }
        }
    } else if explicit_role.is_some() {
        role_members.push((wave_id.to_string(), explicit_role, paths.clone()));
    }
    let prod_test_violations =
        crate::seam_waves::check_prod_test_separation_in_root(&role_members, project_root);
    if !prod_test_violations.is_empty() {
        return Ok(json::obj(vec![
            ("wave_id", json::s(wave_id)),
            ("status", json::s("blocked")),
            ("error", json::s("prod_test_separation_violation")),
            ("paths", json::string_list(&paths)),
            ("prod_test_violations", json::arr(prod_test_violations)),
            ("applied", json::b(false)),
        ]));
    }
    let my_agents: Vec<String> = waves
        .get(wave_id)
        .map(|w| w.agents.clone())
        .unwrap_or_default();
    let mut collisions = Vec::new();
    let owner_for_agent = |aid: &str| {
        waves
            .values()
            .find(|w| w.state != WavePhase::WaveClosed && w.agents.iter().any(|a| a == aid))
            .map(|w| w.wave_id.clone())
            .unwrap_or_else(|| format!("agent:{aid}"))
    };
    let now = util::now();
    for path in &paths {
        for other in waves
            .values()
            .filter(|w| w.wave_id != wave_id && w.state != WavePhase::WaveClosed)
        {
            if other
                .write_set
                .iter()
                .any(|g| globs_overlap(g, path, project_root))
            {
                collisions.push(json::obj(vec![
                    ("path", json::s(path)),
                    ("owner_wave", json::s(&other.wave_id)),
                    ("owner_state", json::s(other.state.as_str())),
                ]));
            }
        }
        for lock in state
            .locks
            .iter()
            .filter(|l| l.locked_at + l.lock_ttl > now)
        {
            let mine = agent_id == Some(lock.locked_by.as_str())
                || my_agents.iter().any(|a| a == &lock.locked_by);
            if !mine && globs_overlap(&lock.document_path, path, project_root) {
                collisions.push(json::obj(vec![
                    ("path", json::s(path)),
                    ("owner_wave", json::s(owner_for_agent(&lock.locked_by))),
                    ("owner_agent", json::s(&lock.locked_by)),
                ]));
            }
        }
        for agent in state.agents.iter().filter(|a| a.status == "active") {
            let mine = agent_id == Some(agent.agent_id.as_str())
                || my_agents.iter().any(|a| a == &agent.agent_id);
            if !mine
                && act_lock::agent_scope(state, &agent.agent_id)
                    .iter()
                    .any(|g| globs_overlap(g, path, project_root))
            {
                collisions.push(json::obj(vec![
                    ("path", json::s(path)),
                    ("owner_wave", json::s(owner_for_agent(&agent.agent_id))),
                    ("owner_agent", json::s(&agent.agent_id)),
                ]));
            }
        }
    }
    if !collisions.is_empty() {
        let owner_wave = collisions[0]
            .get("owner_wave")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        return Ok(json::obj(vec![
            ("wave_id", json::s(wave_id)),
            ("status", json::s("colliding")),
            ("owner_wave", json::s(owner_wave)),
            ("paths", json::string_list(&paths)),
            ("collisions", json::arr(collisions)),
            ("applied", json::b(false)),
        ]));
    }

    let mut applied = false;
    if apply {
        if let Some(pause) = crate::wave_barrier::active_commit_pause(state) {
            return Ok(json::obj(vec![
                ("wave_id", json::s(wave_id)),
                ("status", json::s("blocked")),
                ("error", json::s("commit_pause_active")),
                ("commit_pause", pause.to_value()),
                ("paths", json::string_list(&paths)),
                ("applied", json::b(false)),
            ]));
        }
        let Some(existing) = waves.get(wave_id) else {
            return Ok(json::obj(vec![
                ("wave_id", json::s(wave_id)),
                ("status", json::s("blocked")),
                ("error", json::s("wave_not_found")),
                (
                    "reason",
                    json::s(format!(
                        "wave {wave_id:?} does not exist; open it via wave_barrier(action=\"open\") before applying scope expansion"
                    )),
                ),
                ("paths", json::string_list(&paths)),
                ("applied", json::b(false)),
            ]));
        };
        if existing.state != WavePhase::Open {
            return Ok(json::obj(vec![
                ("wave_id", json::s(wave_id)),
                ("status", json::s("blocked")),
                ("error", json::s("wave_not_open")),
                ("wave_state", json::s(existing.state.as_str())),
                ("paths", json::string_list(&paths)),
                ("applied", json::b(false)),
            ]));
        }
        if let Some(blocking) = waves.values().find(|w| w.state == WavePhase::WaveVerified) {
            return Ok(json::obj(vec![
                ("wave_id", json::s(wave_id)),
                ("status", json::s("blocked")),
                ("error", json::s("wave_uncommitted_barrier")),
                ("blocking_wave", json::s(&blocking.wave_id)),
                ("blocking_state", json::s(blocking.state.as_str())),
                ("paths", json::string_list(&paths)),
                ("applied", json::b(false)),
            ]));
        }
        let now = util::now();
        let mut updated = existing.clone();
        for p in &paths {
            if !updated.write_set.contains(p) {
                updated.write_set.push(p.clone());
            }
        }
        updated.updated_at = now;
        state.record_event(WAVE_BARRIER_TOPIC, updated.to_value());
        if let Some(agent) = agent_id {
            let mut scope = act_lock::agent_scope(state, agent);
            if !scope.is_empty() {
                for p in &paths {
                    if !scope.contains(p) {
                        scope.push(p.clone());
                    }
                }
                let _ = crate::act_board::update_agent_status(state, agent, None, Some(scope));
            }
        }
        applied = true;
    }

    Ok(json::obj(vec![
        ("wave_id", json::s(wave_id)),
        ("status", json::s("free")),
        ("paths", json::string_list(&paths)),
        ("applied", json::b(applied)),
    ]))
}
