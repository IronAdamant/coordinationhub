//! Idea 1.12: 2-Phase Atomic Stage 4 `KEEP` Curation Barrier.
//!
//! Tracks wave lifecycle transitions through:
//! `OPEN -> WAVE_VERIFIED -> HEAD_ADVANCED -> WAVE_CLOSED`
//! - Refuses opening mutating Wave K+1 lock sets while Wave K sits in
//!   `WAVE_VERIFIED` (uncommitted).
//! - Records verified `commit_sha` (checked against live `git rev-parse HEAD`
//!   when inside a git repository).
//! - Holds a repo-wide commit-pause lock on Phase 1 signing failure/timeout
//!   blocking all mutating dispatches until `HEAD` advances or an operator
//!   explicitly aborts/unstages (`operator_confirmed: true`).

use crate::act_lock::globs_overlap;
use crate::db::State;
use crate::json::{self, Value};
use crate::ratchet::{self, StagnationAnswers};
use crate::seam_waves;
use crate::util;
use crate::wave_state::{
    barrier_status, check_advance_head_progression, check_existing_wave_reopen,
    check_open_agent_and_lock_conflicts, git_head_sha, need_str, opt_str, str_list,
    verify_live_git_head,
};
use std::collections::BTreeMap;
use std::path::Path;

pub(crate) use crate::wave_state::{git_readonly, is_commit_sha};

pub use crate::wave_state::{
    active_commit_pause, load_waves, lock_barrier_refusal, CommitPause, WavePhase, WaveRecord,
    COMMIT_PAUSE_TOPIC, WAVE_BARRIER_TOPIC,
};

/// `wave_barrier` state machine dispatcher.
pub fn handle_barrier_tool(
    state: &mut State,
    args: &Value,
    project_root: Option<&Path>,
) -> Result<Value, String> {
    match opt_str(args, "action").unwrap_or("status") {
        "status" => Ok(barrier_status(state, opt_str(args, "wave_id"))),
        "open" | "launch" => open_wave(state, args, project_root),
        "mark_verified" => transition_verified(state, args, project_root),
        "commit_pause" => engage_commit_pause(state, args, project_root),
        "advance_head" => advance_head(state, args, project_root),
        "close" => close_wave(state, args, project_root),
        "abort_pause" => abort_commit_pause(state, args),
        other => Err(format!(
            "wave_barrier: unknown action {other:?} (expected open, mark_verified, commit_pause, advance_head, close, abort_pause, or status)"
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn check_open_preconditions(
    state: &State,
    waves: &BTreeMap<String, WaveRecord>,
    wave_id: &str,
    args: &Value,
    agents_arg: &[String],
    has_agents_arg: bool,
    raw_write_set: &[String],
    write_set: &[String],
    has_write_set_arg: bool,
    project_root: Option<&Path>,
) -> Option<Value> {
    if let Some(pause) = active_commit_pause(state) {
        return Some(json::obj(vec![
            ("opened", json::b(false)),
            ("error", json::s("commit_pause_active")),
            ("commit_pause", pause.to_value()),
        ]));
    }
    let generation = args.get("generation").and_then(Value::as_i64).unwrap_or(1);
    let surgical_round = args
        .get("surgical_round")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if generation < 1 || surgical_round < 0 {
        return Some(json::obj(vec![
            ("opened", json::b(false)),
            ("error", json::s("invalid_generation_bounds")),
            ("wave_id", json::s(wave_id)),
            ("generation", json::i(generation)),
            ("surgical_round", json::i(surgical_round)),
        ]));
    }
    let protected_hits = crate::scope_expansion::find_protected_scope_hits(
        state,
        raw_write_set,
        write_set,
        &[],
        project_root,
    );
    if !protected_hits.is_empty() {
        return Some(json::obj(vec![
            ("opened", json::b(false)),
            ("error", json::s("write_set_protected")),
            ("wave_id", json::s(wave_id)),
            ("protected_paths", json::arr(protected_hits)),
        ]));
    }
    if let Some(existing) = waves.get(wave_id) {
        if let Some(rejection) = check_existing_wave_reopen(
            existing,
            wave_id,
            generation,
            surgical_round,
            agents_arg,
            has_agents_arg,
            write_set,
            has_write_set_arg,
            opt_str(args, "scope_fingerprint"),
        ) {
            return Some(rejection);
        }
    }
    let effective_agents = if agents_arg.is_empty() {
        waves
            .get(wave_id)
            .map(|w| w.agents.as_slice())
            .unwrap_or(&[])
    } else {
        agents_arg
    };
    if let Some(rejection) = check_open_agent_and_lock_conflicts(
        state,
        wave_id,
        effective_agents,
        write_set,
        project_root,
    ) {
        return Some(rejection);
    }
    if let Some(blocking) = waves.values().find(|w| w.state == WavePhase::WaveVerified) {
        return Some(json::obj(vec![
            ("opened", json::b(false)),
            ("error", json::s("wave_uncommitted_barrier")),
            ("blocking_wave", json::s(&blocking.wave_id)),
            ("blocking_state", json::s(blocking.state.as_str())),
        ]));
    }
    let stagnation = StagnationAnswers {
        disk_state_advanced: args.get("disk_state_advanced").and_then(Value::as_bool),
        hypothesis_falsified: args.get("hypothesis_falsified").and_then(Value::as_bool),
        next_move_structurally_different: args
            .get("next_move_structurally_different")
            .and_then(Value::as_bool),
    };
    let gen_verdict = ratchet::check_generation_gate(
        state,
        wave_id,
        generation,
        surgical_round,
        opt_str(args, "scope_fingerprint"),
        stagnation,
    );
    if gen_verdict.get("allowed").and_then(Value::as_bool) != Some(true) {
        return Some(json::obj(vec![
            ("opened", json::b(false)),
            ("error", json::s("generation_gate_blocked")),
            ("generation_verdict", gen_verdict),
        ]));
    }
    let req_committed = args
        .get("require_upstream_committed")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let upstream_issues = seam_waves::check_upstream_prerequisites(
        state,
        opt_str(args, "upstream_wave_id"),
        opt_str(args, "seam_handoff_path"),
        req_committed,
        project_root,
    );
    if !upstream_issues.is_empty() {
        return Some(json::obj(vec![
            ("opened", json::b(false)),
            ("error", json::s("upstream_prerequisite_failed")),
            ("upstream_issues", json::arr(upstream_issues)),
        ]));
    }
    for other in waves
        .values()
        .filter(|w| w.wave_id != wave_id && w.state != WavePhase::WaveClosed)
    {
        for path in write_set {
            if other
                .write_set
                .iter()
                .any(|g| globs_overlap(g, path, project_root))
            {
                return Some(json::obj(vec![
                    ("opened", json::b(false)),
                    ("error", json::s("write_set_collision")),
                    ("owner_wave", json::s(&other.wave_id)),
                    ("colliding_path", json::s(path)),
                ]));
            }
        }
    }
    None
}

fn open_wave(
    state: &mut State,
    args: &Value,
    project_root: Option<&Path>,
) -> Result<Value, String> {
    let wave_id = need_str("wave_barrier", args, "wave_id")?;
    let waves = load_waves(state);
    let has_write_set_arg = matches!(args.get("write_set"), Some(v) if !matches!(v, Value::Null));
    let raw_write_set: Vec<String> = args
        .get("write_set")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let write_set: Vec<String> = raw_write_set
        .iter()
        .map(|p| util::normalize_path(p, project_root))
        .collect();
    let has_agents_arg = matches!(args.get("agents"), Some(v) if !matches!(v, Value::Null));
    let agents_arg = str_list(args, "agents");
    if let Some(rejection) = check_open_preconditions(
        state,
        &waves,
        wave_id,
        args,
        &agents_arg,
        has_agents_arg,
        &raw_write_set,
        &write_set,
        has_write_set_arg,
        project_root,
    ) {
        return Ok(rejection);
    }
    let prev = waves.get(wave_id);
    let live_head = project_root
        .filter(|r| crate::velum::root::has_git_marker(r))
        .and_then(git_head_sha)
        .map(|s| s.to_ascii_lowercase());
    let rec = WaveRecord {
        wave_id: wave_id.to_string(),
        state: WavePhase::Open,
        agents: if agents_arg.is_empty() {
            prev.map(|p| p.agents.clone()).unwrap_or_default()
        } else {
            agents_arg
        },
        write_set: if has_write_set_arg {
            write_set
        } else {
            prev.map(|p| p.write_set.clone()).unwrap_or_default()
        },
        upstream_wave_id: opt_str(args, "upstream_wave_id")
            .map(str::to_string)
            .or_else(|| prev.and_then(|p| p.upstream_wave_id.clone())),
        seam_handoff_path: opt_str(args, "seam_handoff_path")
            .map(str::to_string)
            .or_else(|| prev.and_then(|p| p.seam_handoff_path.clone())),
        base_head: prev.and_then(|p| p.base_head.clone()).or(live_head),
        commit_sha: None,
        generation: args.get("generation").and_then(Value::as_i64).unwrap_or(1),
        surgical_round: args
            .get("surgical_round")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        scope_fingerprint: opt_str(args, "scope_fingerprint")
            .map(str::to_string)
            .or_else(|| prev.and_then(|p| p.scope_fingerprint.clone())),
        updated_at: util::now(),
    };
    state.record_event(WAVE_BARRIER_TOPIC, rec.to_value());
    Ok(json::obj(vec![
        ("opened", json::b(true)),
        ("wave", rec.to_value()),
    ]))
}

fn transition_verified(
    state: &mut State,
    args: &Value,
    project_root: Option<&Path>,
) -> Result<Value, String> {
    let wave_id = need_str("wave_barrier", args, "wave_id")?;
    if let Some(pause) = active_commit_pause(state) {
        return Err(format!(
            "wave_barrier: repo-wide commit_pause is active for wave {:?}; resolve commit_pause before mark_verified",
            pause.wave_id
        ));
    }
    let Some(mut rec) = load_waves(state).remove(wave_id) else {
        return Err(format!(
            "wave_barrier: unknown wave {wave_id:?}; open the wave before mark_verified"
        ));
    };
    if rec.state != WavePhase::Open {
        return Err(format!(
            "wave_barrier: wave {wave_id:?} in {} cannot transition to WAVE_VERIFIED (must be OPEN)",
            rec.state.as_str()
        ));
    }
    if rec.base_head.is_none() {
        rec.base_head = project_root
            .filter(|r| crate::velum::root::has_git_marker(r))
            .and_then(git_head_sha)
            .map(|s| s.to_ascii_lowercase());
    }
    rec.state = WavePhase::WaveVerified;
    rec.updated_at = util::now();
    state.record_event(WAVE_BARRIER_TOPIC, rec.to_value());
    Ok(json::obj(vec![
        ("transitioned", json::b(true)),
        ("wave", rec.to_value()),
    ]))
}

fn engage_commit_pause(
    state: &mut State,
    args: &Value,
    project_root: Option<&Path>,
) -> Result<Value, String> {
    let wave_id = need_str("wave_barrier", args, "wave_id")?;
    if let Some(existing) = active_commit_pause(state) {
        return Err(format!(
            "wave_barrier: repo-wide commit_pause is already active for wave {:?}; advance HEAD or abort_pause before engaging another commit_pause",
            existing.wave_id
        ));
    }
    let Some(mut rec) = load_waves(state).remove(wave_id) else {
        return Err(format!(
            "wave_barrier: unknown wave {wave_id:?}; open the wave before engaging commit_pause"
        ));
    };
    if !matches!(rec.state, WavePhase::Open | WavePhase::WaveVerified) {
        return Err(format!(
            "wave_barrier: wave {wave_id:?} in {} cannot enter commit_pause",
            rec.state.as_str()
        ));
    }
    let live_head = match project_root.filter(|r| crate::velum::root::has_git_marker(r)) {
        Some(root) => Some(git_head_sha(root).ok_or_else(|| {
            format!(
                "wave_barrier: unable to read git HEAD in {}",
                root.display()
            )
        })?),
        None => None,
    };
    let expected_head = match opt_str(args, "expected_head") {
        Some(sha) => {
            if !is_commit_sha(sha) {
                return Err(format!(
                    "wave_barrier: expected_head {sha:?} must be 40- or 64-char hex"
                ));
            }
            if let Some(actual) = &live_head {
                if !actual.eq_ignore_ascii_case(sha) {
                    return Err(format!(
                        "wave_barrier: expected_head ({sha}) does not match live git HEAD ({actual})"
                    ));
                }
            }
            Some(sha.to_ascii_lowercase())
        }
        None => live_head.map(|s| s.to_ascii_lowercase()),
    };
    let reason = opt_str(args, "reason").unwrap_or("Phase 1 signing failed or timed out");
    let now = util::now();
    rec.state = WavePhase::WaveVerified;
    rec.updated_at = now;
    state.record_event(WAVE_BARRIER_TOPIC, rec.to_value());
    let pause = CommitPause {
        active: true,
        wave_id: wave_id.to_string(),
        reason: reason.to_string(),
        expected_head,
        commit_msg_file: opt_str(args, "commit_msg_file").map(str::to_string),
        paused_at: now,
        resolved_by: None,
    };
    state.record_event(COMMIT_PAUSE_TOPIC, pause.to_value());
    Ok(json::obj(vec![
        ("paused", json::b(true)),
        ("commit_pause", pause.to_value()),
        ("wave", rec.to_value()),
        (
            "hint",
            json::s("Staged .git/index and commit message file preserved intact. Advance HEAD then call advance_head, or abort_pause with operator_confirmed=true."),
        ),
    ]))
}

fn advance_head(
    state: &mut State,
    args: &Value,
    project_root: Option<&Path>,
) -> Result<Value, String> {
    let wave_id = need_str("wave_barrier", args, "wave_id")?;
    let commit_sha = need_str("wave_barrier", args, "commit_sha")?;
    if !is_commit_sha(commit_sha) {
        return Err(format!(
            "wave_barrier: commit_sha {commit_sha:?} must be 40- or 64-char hex"
        ));
    }
    let mut waves = load_waves(state);
    let Some(mut rec) = waves.remove(wave_id) else {
        return Err(format!("wave_barrier: unknown wave {wave_id:?}"));
    };
    if rec.state != WavePhase::WaveVerified {
        return Err(format!(
            "wave_barrier: wave {wave_id:?} must be WAVE_VERIFIED before advancing HEAD (got {})",
            rec.state.as_str()
        ));
    }
    let pause = active_commit_pause(state);
    check_advance_head_progression(&waves, &rec, pause.as_ref(), commit_sha)?;
    verify_live_git_head(project_root, commit_sha, "does not match commit_sha")?;
    rec.state = WavePhase::HeadAdvanced;
    rec.commit_sha = Some(commit_sha.to_ascii_lowercase());
    rec.updated_at = util::now();
    state.record_event(WAVE_BARRIER_TOPIC, rec.to_value());
    let mut cleared = false;
    if let Some(mut p) = pause.filter(|p| p.wave_id == wave_id) {
        p.active = false;
        p.resolved_by = Some(format!("head_advanced:{commit_sha}"));
        state.record_event(COMMIT_PAUSE_TOPIC, p.to_value());
        cleared = true;
    }
    Ok(json::obj(vec![
        ("advanced", json::b(true)),
        ("commit_pause_cleared", json::b(cleared)),
        ("wave", rec.to_value()),
    ]))
}

fn close_wave(
    state: &mut State,
    args: &Value,
    project_root: Option<&Path>,
) -> Result<Value, String> {
    let wave_id = need_str("wave_barrier", args, "wave_id")?;
    let Some(mut rec) = load_waves(state).remove(wave_id) else {
        return Err(format!("wave_barrier: unknown wave {wave_id:?}"));
    };
    if rec.state != WavePhase::HeadAdvanced {
        return Err(format!(
            "wave_barrier: wave {wave_id:?} must be HEAD_ADVANCED before closing (got {})",
            rec.state.as_str()
        ));
    }
    let Some(recorded_sha) = rec.commit_sha.clone() else {
        return Err(format!("wave_barrier: wave {wave_id:?} lacks commit_sha"));
    };
    if let Some(given) = opt_str(args, "commit_sha") {
        if !given.eq_ignore_ascii_case(&recorded_sha) {
            return Err(format!(
                "wave_barrier: commit_sha mismatch (given {given}, recorded {recorded_sha})"
            ));
        }
    }
    verify_live_git_head(project_root, &recorded_sha, "drifted from wave commit_sha")?;
    rec.state = WavePhase::WaveClosed;
    rec.updated_at = util::now();
    state.record_event(WAVE_BARRIER_TOPIC, rec.to_value());
    Ok(json::obj(vec![
        ("closed", json::b(true)),
        ("wave", rec.to_value()),
    ]))
}

fn abort_commit_pause(state: &mut State, args: &Value) -> Result<Value, String> {
    if args.get("operator_confirmed").and_then(Value::as_bool) != Some(true) {
        return Err("wave_barrier: abort_pause requires operator_confirmed=true".into());
    }
    let Some(mut pause) = active_commit_pause(state) else {
        return Ok(json::obj(vec![
            ("aborted", json::b(false)),
            ("reason", json::s("no_active_commit_pause")),
        ]));
    };
    pause.active = false;
    pause.resolved_by = Some(
        opt_str(args, "reason")
            .unwrap_or("operator_abort_unstage")
            .to_string(),
    );
    state.record_event(COMMIT_PAUSE_TOPIC, pause.to_value());
    if let Some(mut rec) = load_waves(state).remove(&pause.wave_id) {
        rec.state = WavePhase::Open;
        rec.updated_at = util::now();
        state.record_event(WAVE_BARRIER_TOPIC, rec.to_value());
    }
    Ok(json::obj(vec![
        ("aborted", json::b(true)),
        ("commit_pause", pause.to_value()),
    ]))
}
