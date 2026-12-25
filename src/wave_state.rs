//! Durable wave barrier records and read-side state projections (Idea 1.12).
//!
//! Separated from transition handlers in `wave_barrier.rs` so state queries,
//! lock-barrier refusal checks, and serialization remain modular and compact.

use crate::act_lock::{self, globs_overlap};
use crate::db::State;
use crate::json::{self, Value};
use crate::ratchet;
use crate::util;
use std::collections::BTreeMap;
use std::path::Path;

/// Durable event topic for wave barrier transitions.
pub const WAVE_BARRIER_TOPIC: &str = "wave.barrier";

/// Durable event topic for repo-wide commit-pause lock transitions.
pub const COMMIT_PAUSE_TOPIC: &str = "wave.commit_pause";

/// Lifecycle state of a tracked wave under the 2-Phase Atomic `KEEP` Barrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavePhase {
    Open,
    WaveVerified,
    HeadAdvanced,
    WaveClosed,
}

impl WavePhase {
    pub fn as_str(self) -> &'static str {
        match self {
            WavePhase::Open => "OPEN",
            WavePhase::WaveVerified => "WAVE_VERIFIED",
            WavePhase::HeadAdvanced => "HEAD_ADVANCED",
            WavePhase::WaveClosed => "WAVE_CLOSED",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "OPEN" => Some(WavePhase::Open),
            "WAVE_VERIFIED" => Some(WavePhase::WaveVerified),
            "HEAD_ADVANCED" => Some(WavePhase::HeadAdvanced),
            "WAVE_CLOSED" => Some(WavePhase::WaveClosed),
            _ => None,
        }
    }
}

/// Reconstructed durable state of one wave.
#[derive(Clone, Debug, PartialEq)]
pub struct WaveRecord {
    pub wave_id: String,
    pub state: WavePhase,
    pub agents: Vec<String>,
    pub write_set: Vec<String>,
    pub upstream_wave_id: Option<String>,
    pub seam_handoff_path: Option<String>,
    pub base_head: Option<String>,
    pub commit_sha: Option<String>,
    pub generation: i64,
    pub surgical_round: i64,
    pub scope_fingerprint: Option<String>,
    pub updated_at: f64,
}

impl WaveRecord {
    pub fn to_value(&self) -> Value {
        json::obj(vec![
            ("wave_id", json::s(&self.wave_id)),
            ("state", json::s(self.state.as_str())),
            ("agents", json::string_list(&self.agents)),
            ("write_set", json::string_list(&self.write_set)),
            ("upstream_wave_id", json::opt_string(&self.upstream_wave_id)),
            (
                "seam_handoff_path",
                json::opt_string(&self.seam_handoff_path),
            ),
            ("base_head", json::opt_string(&self.base_head)),
            ("commit_sha", json::opt_string(&self.commit_sha)),
            ("generation", json::i(self.generation)),
            ("surgical_round", json::i(self.surgical_round)),
            (
                "scope_fingerprint",
                json::opt_string(&self.scope_fingerprint),
            ),
            ("updated_at", json::f(self.updated_at)),
        ])
    }

    pub(crate) fn from_value(v: &Value, created_at: f64) -> Option<Self> {
        let wave_id = opt_str(v, "wave_id")?.to_string();
        let state = opt_str(v, "state").and_then(WavePhase::parse)?;
        Some(Self {
            wave_id,
            state,
            agents: str_list(v, "agents"),
            write_set: str_list(v, "write_set"),
            upstream_wave_id: opt_str(v, "upstream_wave_id").map(str::to_string),
            seam_handoff_path: opt_str(v, "seam_handoff_path").map(str::to_string),
            base_head: opt_str(v, "base_head").map(str::to_string),
            commit_sha: opt_str(v, "commit_sha").map(str::to_string),
            generation: v.get("generation").and_then(Value::as_i64).unwrap_or(1),
            surgical_round: v.get("surgical_round").and_then(Value::as_i64).unwrap_or(0),
            scope_fingerprint: opt_str(v, "scope_fingerprint").map(str::to_string),
            updated_at: v
                .get("updated_at")
                .and_then(Value::as_f64)
                .unwrap_or(created_at),
        })
    }
}

/// Repo-wide commit-pause lock engaged on Phase 1 signing failure or timeout.
#[derive(Clone, Debug, PartialEq)]
pub struct CommitPause {
    pub active: bool,
    pub wave_id: String,
    pub reason: String,
    pub expected_head: Option<String>,
    pub commit_msg_file: Option<String>,
    pub paused_at: f64,
    pub resolved_by: Option<String>,
}

impl CommitPause {
    pub fn to_value(&self) -> Value {
        json::obj(vec![
            ("active", json::b(self.active)),
            ("wave_id", json::s(&self.wave_id)),
            ("reason", json::s(&self.reason)),
            ("expected_head", json::opt_string(&self.expected_head)),
            ("commit_msg_file", json::opt_string(&self.commit_msg_file)),
            ("paused_at", json::f(self.paused_at)),
            ("resolved_by", json::opt_string(&self.resolved_by)),
        ])
    }

    pub(crate) fn from_value(v: &Value, created_at: f64) -> Option<Self> {
        Some(Self {
            active: v.get("active").and_then(Value::as_bool)?,
            wave_id: opt_str(v, "wave_id").unwrap_or("").to_string(),
            reason: opt_str(v, "reason").unwrap_or("").to_string(),
            expected_head: opt_str(v, "expected_head").map(str::to_string),
            commit_msg_file: opt_str(v, "commit_msg_file").map(str::to_string),
            paused_at: v
                .get("paused_at")
                .and_then(Value::as_f64)
                .unwrap_or(created_at),
            resolved_by: opt_str(v, "resolved_by").map(str::to_string),
        })
    }
}

/// Reconstructs the latest state of every wave from durable `hub_events`.
pub fn load_waves(state: &State) -> BTreeMap<String, WaveRecord> {
    let mut waves = BTreeMap::new();
    for event in &state.hub_events {
        if event.topic != WAVE_BARRIER_TOPIC {
            continue;
        }
        if let Ok(payload) = json::parse_stored(&event.payload) {
            if let Some(rec) = WaveRecord::from_value(&payload, event.created_at) {
                waves.insert(rec.wave_id.clone(), rec);
            }
        }
    }
    waves
}

/// Returns the active repo-wide commit-pause lock, if engaged.
pub fn active_commit_pause(state: &State) -> Option<CommitPause> {
    for event in state.hub_events.iter().rev() {
        if event.topic != COMMIT_PAUSE_TOPIC {
            continue;
        }
        if let Ok(payload) = json::parse_stored(&event.payload) {
            if let Some(pause) = CommitPause::from_value(&payload, event.created_at) {
                return pause.active.then_some(pause);
            }
        }
    }
    None
}

/// Refusal payload if a mutating lock or write gate for `agent_id` is blocked by
/// an active repo-wide commit-pause lock or an uncommitted `WAVE_VERIFIED` wave.
pub fn lock_barrier_refusal(state: &State, agent_id: &str) -> Option<Value> {
    if let Some(pause) = active_commit_pause(state) {
        return Some(json::obj(vec![
            ("acquired", json::b(false)),
            ("error", json::s("commit_pause_active")),
            ("commit_pause", pause.to_value()),
            (
                "reason",
                json::s(format!(
                    "repo-wide commit-pause lock active for wave {:?} ({}); advance HEAD or abort_pause",
                    pause.wave_id, pause.reason
                )),
            ),
        ]));
    }
    for wave in load_waves(state).values() {
        if wave.state == WavePhase::WaveVerified
            && !wave.agents.iter().any(|member| member == agent_id)
        {
            return Some(json::obj(vec![
                ("acquired", json::b(false)),
                ("error", json::s("wave_uncommitted_barrier")),
                ("blocking_wave", json::s(&wave.wave_id)),
                ("blocking_state", json::s(wave.state.as_str())),
                (
                    "reason",
                    json::s(format!(
                        "wave {:?} is in WAVE_VERIFIED (uncommitted); commit and close it before mutating Wave K+1",
                        wave.wave_id
                    )),
                ),
            ]));
        }
    }
    None
}

pub(crate) fn opt_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    match v.get(key) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
        _ => None,
    }
}

pub(crate) fn need_str<'a>(tool: &str, v: &'a Value, key: &str) -> Result<&'a str, String> {
    opt_str(v, key).ok_or_else(|| format!("{tool}: {key} is required"))
}

pub(crate) fn str_list(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn same_write_set(a: &[String], b: &[String]) -> bool {
    a.iter().all(|x| b.iter().any(|y| util::same_path(x, y)))
        && b.iter().all(|y| a.iter().any(|x| util::same_path(x, y)))
}

pub(crate) fn same_agent_set(a: &[String], b: &[String]) -> bool {
    a.iter().all(|x| b.iter().any(|y| x == y)) && b.iter().all(|y| a.iter().any(|x| x == y))
}

/// Checks Zero-Reuse Ratchet lockout on wave agents and write-set collisions
/// against active file locks and active agents' declared scopes.
pub(crate) fn check_open_agent_and_lock_conflicts(
    state: &State,
    wave_id: &str,
    effective_agents: &[String],
    write_set: &[String],
    project_root: Option<&Path>,
) -> Option<Value> {
    for agent_id in effective_agents {
        if let Some(blocked) = ratchet::blocked_session(state, agent_id) {
            return Some(json::obj(vec![
                ("opened", json::b(false)),
                ("error", json::s("zero_reuse_ratchet")),
                ("wave_id", json::s(wave_id)),
                ("agent_id", json::s(agent_id)),
                ("previous_outcome", json::s(&blocked.outcome)),
                (
                    "resume_block_reason",
                    json::opt_string(&blocked.resume_block_reason),
                ),
                ("directive", json::s("SPAWN_FRESH_WORKER")),
            ]));
        }
    }
    let now = util::now();
    for path in write_set {
        for lock in state
            .locks
            .iter()
            .filter(|l| l.locked_at + l.lock_ttl > now)
        {
            if !effective_agents.iter().any(|a| a == &lock.locked_by)
                && globs_overlap(&lock.document_path, path, project_root)
            {
                return Some(json::obj(vec![
                    ("opened", json::b(false)),
                    ("error", json::s("write_set_collision")),
                    ("owner_agent", json::s(&lock.locked_by)),
                    ("colliding_path", json::s(path)),
                ]));
            }
        }
        for agent in state.agents.iter().filter(|a| a.status == "active") {
            if !effective_agents.iter().any(|a| a == &agent.agent_id)
                && act_lock::agent_scope(state, &agent.agent_id)
                    .iter()
                    .any(|g| globs_overlap(g, path, project_root))
            {
                return Some(json::obj(vec![
                    ("opened", json::b(false)),
                    ("error", json::s("write_set_collision")),
                    ("owner_agent", json::s(&agent.agent_id)),
                    ("colliding_path", json::s(path)),
                ]));
            }
        }
    }
    None
}

/// Rejects re-opening a non-`OPEN` wave, resetting an `OPEN` wave's
/// `generation`/`surgical_round` downward, or tampering with its `agents`,
/// `write_set`, or `scope_fingerprint`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_existing_wave_reopen(
    existing: &WaveRecord,
    wave_id: &str,
    generation: i64,
    surgical_round: i64,
    agents: &[String],
    has_agents_arg: bool,
    write_set: &[String],
    has_write_set_arg: bool,
    requested_fp: Option<&str>,
) -> Option<Value> {
    if existing.state != WavePhase::Open {
        return Some(json::obj(vec![
            ("opened", json::b(false)),
            ("error", json::s("wave_already_exists")),
            ("wave_id", json::s(wave_id)),
            ("existing_state", json::s(existing.state.as_str())),
            (
                "reason",
                json::s(format!(
                    "wave {wave_id:?} already exists in state {} and cannot be reset to OPEN; use a distinct wave_id",
                    existing.state.as_str()
                )),
            ),
        ]));
    }
    if generation < existing.generation
        || (generation == existing.generation && surgical_round < existing.surgical_round)
    {
        return Some(json::obj(vec![
            ("opened", json::b(false)),
            ("error", json::s("wave_reopen_regression")),
            ("wave_id", json::s(wave_id)),
            ("existing_generation", json::i(existing.generation)),
            ("existing_surgical_round", json::i(existing.surgical_round)),
            ("requested_generation", json::i(generation)),
            ("requested_surgical_round", json::i(surgical_round)),
        ]));
    }
    if has_agents_arg && !same_agent_set(&existing.agents, agents) {
        return Some(json::obj(vec![
            ("opened", json::b(false)),
            ("error", json::s("wave_agents_conflict")),
            ("wave_id", json::s(wave_id)),
            ("existing_agents", json::string_list(&existing.agents)),
            ("requested_agents", json::string_list(agents)),
        ]));
    }
    if has_write_set_arg && !same_write_set(&existing.write_set, write_set) {
        return Some(json::obj(vec![
            ("opened", json::b(false)),
            ("error", json::s("wave_write_set_conflict")),
            ("wave_id", json::s(wave_id)),
            ("existing_write_set", json::string_list(&existing.write_set)),
            ("requested_write_set", json::string_list(write_set)),
        ]));
    }
    if let (Some(prev_fp), Some(req_fp)) = (existing.scope_fingerprint.as_deref(), requested_fp) {
        if prev_fp != req_fp {
            return Some(json::obj(vec![
                ("opened", json::b(false)),
                ("error", json::s("wave_scope_fingerprint_conflict")),
                ("wave_id", json::s(wave_id)),
                ("existing_scope_fingerprint", json::s(prev_fp)),
                ("requested_scope_fingerprint", json::s(req_fp)),
            ]));
        }
    }
    None
}

/// Read-only status summary of all waves and any active commit-pause lock.
pub(crate) fn barrier_status(state: &State, wave_filter: Option<&str>) -> Value {
    let waves = load_waves(state);
    let pause = active_commit_pause(state);
    let uncommitted: Vec<String> = waves
        .values()
        .filter(|w| w.state == WavePhase::WaveVerified)
        .map(|w| w.wave_id.clone())
        .collect();
    let list: Vec<Value> = waves
        .values()
        .filter(|w| wave_filter.map(|id| w.wave_id == id).unwrap_or(true))
        .map(WaveRecord::to_value)
        .collect();
    json::obj(vec![
        (
            "mutating_waves_blocked",
            json::b(pause.is_some() || !uncommitted.is_empty()),
        ),
        (
            "commit_pause",
            pause.map(|p| p.to_value()).unwrap_or(Value::Null),
        ),
        ("uncommitted_waves", json::string_list(&uncommitted)),
        ("waves", json::arr(list)),
    ])
}

pub(crate) fn is_commit_sha(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn git_readonly(root: &Path, args: &[&str]) -> Option<std::process::Output> {
    crate::git_exec::git_readonly(root, args)
}

pub(crate) fn git_head_sha(root: &Path) -> Option<String> {
    let out = git_readonly(root, &["rev-parse", "--verify", "-q", "HEAD"])?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8(out.stdout).ok()?.trim().to_string();
    is_commit_sha(&sha).then_some(sha)
}

pub(crate) fn verify_live_git_head(
    project_root: Option<&Path>,
    expected_sha: &str,
    msg: &str,
) -> Result<(), String> {
    let Some(root) = project_root.filter(|r| crate::velum::root::has_git_marker(r)) else {
        return Ok(());
    };
    let actual = git_head_sha(root).ok_or_else(|| {
        format!(
            "wave_barrier: unable to read git HEAD in {}",
            root.display()
        )
    })?;
    if !actual.eq_ignore_ascii_case(expected_sha) {
        return Err(format!(
            "wave_barrier: git HEAD ({actual}) {msg} ({expected_sha})"
        ));
    }
    Ok(())
}

/// Validates that `commit_sha` actually advances past the wave's opening
/// `base_head`, any recorded upstream wave's `commit_sha`, and any active
/// commit-pause `expected_head`.
pub(crate) fn check_advance_head_progression(
    waves: &BTreeMap<String, WaveRecord>,
    rec: &WaveRecord,
    pause: Option<&CommitPause>,
    commit_sha: &str,
) -> Result<(), String> {
    if let Some(p) = pause {
        if p.wave_id != rec.wave_id {
            return Err(format!(
                "wave_barrier: repo-wide commit_pause is held by wave {:?}; cannot advance different wave {:?}",
                p.wave_id, rec.wave_id
            ));
        }
        if p.expected_head
            .as_deref()
            .is_some_and(|prev| prev.eq_ignore_ascii_case(commit_sha))
        {
            return Err(format!(
                "wave_barrier: commit_sha {commit_sha} equals pre-pause HEAD; HEAD has not advanced yet"
            ));
        }
    }
    if rec
        .base_head
        .as_deref()
        .is_some_and(|base| base.eq_ignore_ascii_case(commit_sha))
    {
        return Err(format!(
            "wave_barrier: commit_sha {commit_sha} equals wave opening base_head; HEAD has not advanced with a new commit"
        ));
    }
    if let Some(up_id) = rec.upstream_wave_id.as_deref() {
        if waves
            .get(up_id)
            .and_then(|u| u.commit_sha.as_deref())
            .is_some_and(|u_sha| u_sha.eq_ignore_ascii_case(commit_sha))
        {
            return Err(format!(
                "wave_barrier: commit_sha {commit_sha} equals upstream wave {up_id:?} commit_sha; HEAD has not advanced"
            ));
        }
    }
    Ok(())
}
