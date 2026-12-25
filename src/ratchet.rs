//! Idea 1.10: Zero-Reuse Failed-Agent Ratchet & Generational Recovery
//! (`Gen 1 -> Gen 2 -> SPLIT`).
//!
//! First principles:
//! - A failed or killed worker session carries sunk-cost context pollution
//!   (broken diffs, anchored hypotheses). Resuming it compounds bad patches,
//!   so any failed/killed session is permanently marked `resumable: false` and
//!   all of its file/range locks, claims, and coordinator leases are released
//!   immediately.
//! - Bounded surgical remediation with a fresh writer is capped at
//!   `MAX_SURGICAL_ROUNDS = 2`.
//! - A 3-Question Stagnation Breaker and hard `generation >= 3` refusal on
//!   identical scope prevent infinite retry loops and force `SPLIT` into
//!   narrower leaf waves or read-only `debugger` triage.
//!
//! State is journaled in durable `hub_events` (`session.outcome`,
//! `wave.generation`) preserved across compaction and event retention.

use crate::act_lock;
use crate::db::State;
use crate::json::{self, Value};
use crate::util;

/// Maximum bounded surgical fix rounds permitted before forcing Gen 2 or SPLIT.
pub const MAX_SURGICAL_ROUNDS: i64 = 2;

/// Maximum generations allowed on identical scope (`Gen 1 -> Gen 2 -> SPLIT`).
pub const MAX_GENERATION: i64 = 2;

/// Durable event topic for session outcome and resumability records.
pub const SESSION_TOPIC: &str = "session.outcome";

/// Durable event topic for wave generation/surgical checkpoints.
pub const WAVE_GEN_TOPIC: &str = "wave.generation";

/// Persisted session outcome entry for Zero-Reuse Ratchet enforcement.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionRecord {
    pub agent_id: String,
    pub conversation_id: Option<String>,
    pub wave_id: Option<String>,
    pub generation: i64,
    pub surgical_round: i64,
    pub outcome: String,
    pub resumable: bool,
    pub resume_block_reason: Option<String>,
    pub scope_fingerprint: Option<String>,
    pub updated_at: f64,
}

/// Optional answers to the 3-Question Stagnation Breaker.
#[derive(Clone, Copy, Debug, Default)]
pub struct StagnationAnswers {
    pub disk_state_advanced: Option<bool>,
    pub hypothesis_falsified: Option<bool>,
    pub next_move_structurally_different: Option<bool>,
}

impl SessionRecord {
    pub fn to_value(&self) -> Value {
        let mut pairs = vec![
            ("agent_id", json::s(&self.agent_id)),
            ("conversation_id", json::opt_string(&self.conversation_id)),
            ("wave_id", json::opt_string(&self.wave_id)),
            ("generation", json::i(self.generation)),
            ("surgical_round", json::i(self.surgical_round)),
            ("outcome", json::s(&self.outcome)),
            ("resumable", json::b(self.resumable)),
            ("updated_at", json::f(self.updated_at)),
        ];
        if let Some(reason) = &self.resume_block_reason {
            pairs.push(("resume_block_reason", json::s(reason)));
        }
        if let Some(fp) = &self.scope_fingerprint {
            pairs.push(("scope_fingerprint", json::s(fp)));
        }
        json::obj(pairs)
    }

    fn from_value(v: &Value, created_at: f64) -> Option<Self> {
        let agent_id = v.get("agent_id").and_then(Value::as_str)?.to_string();
        let outcome = v
            .get("outcome")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let resumable = v
            .get("resumable")
            .and_then(Value::as_bool)
            .unwrap_or(!is_failure_outcome(&outcome));
        Some(Self {
            agent_id,
            conversation_id: opt_str(v, "conversation_id").map(str::to_string),
            wave_id: opt_str(v, "wave_id").map(str::to_string),
            generation: v.get("generation").and_then(Value::as_i64).unwrap_or(1),
            surgical_round: v.get("surgical_round").and_then(Value::as_i64).unwrap_or(0),
            outcome,
            resumable,
            resume_block_reason: opt_str(v, "resume_block_reason").map(str::to_string),
            scope_fingerprint: opt_str(v, "scope_fingerprint").map(str::to_string),
            updated_at: v
                .get("updated_at")
                .and_then(Value::as_f64)
                .unwrap_or(created_at),
        })
    }
}

/// True when `outcome` represents a failure or forced termination under the
/// Zero-Reuse Failed-Agent Ratchet.
pub fn is_failure_outcome(outcome: &str) -> bool {
    let low = outcome.trim().to_ascii_lowercase();
    low == "failed"
        || low.starts_with("failed_")
        || low.starts_with("fail_")
        || matches!(
            low.as_str(),
            "killed" | "errored" | "error" | "aborted" | "timed_out" | "crashed" | "rejected"
        )
}

fn session_events(state: &State) -> impl DoubleEndedIterator<Item = SessionRecord> + '_ {
    state.hub_events.iter().filter_map(|event| {
        (event.topic == SESSION_TOPIC)
            .then(|| json::parse_stored(&event.payload).ok())
            .flatten()
            .and_then(|p| SessionRecord::from_value(&p, event.created_at))
    })
}

/// Latest recorded `SessionRecord` matching `id_or_conv` by `agent_id` or `conversation_id`.
pub fn latest_session(state: &State, id_or_conv: &str) -> Option<SessionRecord> {
    session_events(state)
        .rev()
        .find(|r| r.agent_id == id_or_conv || r.conversation_id.as_deref() == Some(id_or_conv))
}

/// Returns the non-resumable `SessionRecord` if `id_or_conv` was EVER locked
/// out by the Zero-Reuse Failed-Agent Ratchet (irreversible once tripped).
pub fn blocked_session(state: &State, id_or_conv: &str) -> Option<SessionRecord> {
    session_events(state).rev().find(|r| {
        !r.resumable
            && (r.agent_id == id_or_conv || r.conversation_id.as_deref() == Some(id_or_conv))
    })
}

/// All recorded session outcomes for `wave_id`, oldest first.
pub fn wave_sessions(state: &State, wave_id: &str) -> Vec<SessionRecord> {
    session_events(state)
        .filter(|r| r.wave_id.as_deref() == Some(wave_id))
        .collect()
}

/// Evaluates whether a wave dispatch at `(wave_id, generation, surgical_round)`
/// is permitted under the 2-round surgical cap and 3-Question Stagnation Breaker.
///
/// Hard invariants:
/// 1. `surgical_round > 2` is ALWAYS blocked (`REVERT_GEN2_OR_SPLIT`).
/// 2. `generation >= 3` on identical scope is ALWAYS hard-blocked (`SPLIT` / `debugger`).
/// 3. If `generation == 2` already failed on identical `(wave_id, scope_fingerprint)`,
///    a repeat Gen 2 on identical scope is also blocked (`SPLIT` / `debugger`).
/// 4. If any of the 3 stagnation answers is explicitly `false` on `generation >= 2`
///    (or after a prior failure on the same wave), blocks and returns `SPLIT` / `debugger`.
pub fn check_generation_gate(
    state: &State,
    wave_id: &str,
    generation: i64,
    surgical_round: i64,
    scope_fingerprint: Option<&str>,
    stagnation: StagnationAnswers,
) -> Value {
    if surgical_round > MAX_SURGICAL_ROUNDS {
        return json::obj(vec![
            ("allowed", json::b(false)),
            ("wave_id", json::s(wave_id)),
            ("generation", json::i(generation)),
            ("surgical_round", json::i(surgical_round)),
            ("max_surgical_rounds", json::i(MAX_SURGICAL_ROUNDS)),
            ("stagnation_tripped", json::b(true)),
            ("reason", json::s("surgical_round_cap_exceeded")),
            ("directive", json::s("SPLIT")),
            (
                "alternatives",
                json::arr(vec![
                    json::s("REVERT_GEN2"),
                    json::s("SPLIT"),
                    json::s("debugger"),
                ]),
            ),
            (
                "error",
                json::s(format!(
                    "wave {wave_id:?}: surgical_round {surgical_round} exceeds cap {MAX_SURGICAL_ROUNDS}; revert to clean Gen 2 or SPLIT / escalate to debugger"
                )),
            ),
        ]);
    }

    let history = wave_sessions(state, wave_id);
    let same_scope = |rec: &SessionRecord| -> bool {
        match (scope_fingerprint, rec.scope_fingerprint.as_deref()) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
    };
    let failed_gen2_same_scope = history
        .iter()
        .any(|rec| rec.generation >= MAX_GENERATION && !rec.resumable && same_scope(rec));

    if generation >= 3 || (generation >= MAX_GENERATION && failed_gen2_same_scope) {
        let why = if generation >= 3 {
            format!(
                "wave {wave_id:?}: generation {generation} >= 3 is hard-blocked on identical scope by the 3-Question Stagnation Breaker; SPLIT into narrower leaf waves or escalate to read-only debugger"
            )
        } else {
            format!(
                "wave {wave_id:?}: generation {generation} already failed on identical scope; SPLIT into narrower leaf waves or escalate to read-only debugger (Gen 3 forbidden)"
            )
        };
        return json::obj(vec![
            ("allowed", json::b(false)),
            ("wave_id", json::s(wave_id)),
            ("generation", json::i(generation)),
            ("surgical_round", json::i(surgical_round)),
            ("max_generation", json::i(MAX_GENERATION)),
            ("stagnation_tripped", json::b(true)),
            ("reason", json::s("stagnation_breaker_gen3_blocked")),
            ("directive", json::s("SPLIT")),
            (
                "alternatives",
                json::arr(vec![json::s("SPLIT"), json::s("debugger")]),
            ),
            ("error", json::s(why)),
        ]);
    }

    let mut failed_questions: Vec<&'static str> = Vec::new();
    if stagnation.disk_state_advanced == Some(false) {
        failed_questions.push("disk_state_advanced");
    }
    if stagnation.hypothesis_falsified == Some(false) {
        failed_questions.push("hypothesis_falsified");
    }
    if stagnation.next_move_structurally_different == Some(false) {
        failed_questions.push("next_move_structurally_different");
    }
    if !failed_questions.is_empty() {
        return json::obj(vec![
            ("allowed", json::b(false)),
            ("wave_id", json::s(wave_id)),
            ("generation", json::i(generation)),
            ("surgical_round", json::i(surgical_round)),
            ("stagnation_tripped", json::b(true)),
            ("reason", json::s("three_question_stagnation_breaker")),
            (
                "failed_questions",
                json::arr(failed_questions.iter().map(|q| json::s(*q)).collect()),
            ),
            ("directive", json::s("SPLIT")),
            (
                "alternatives",
                json::arr(vec![json::s("SPLIT"), json::s("debugger")]),
            ),
            (
                "error",
                json::s(format!(
                    "wave {wave_id:?}: 3-Question Stagnation Breaker tripped on [{}]; SPLIT into smaller leaf waves or escalate to read-only debugger",
                    failed_questions.join(", ")
                )),
            ),
        ]);
    }

    let directive = if generation == 2 {
        "CLEAN_GEN2_WITH_INOCULATION"
    } else if surgical_round > 0 {
        "FRESH_SURGICAL_WRITER"
    } else {
        "PROCEED_GEN1"
    };
    json::obj(vec![
        ("allowed", json::b(true)),
        ("wave_id", json::s(wave_id)),
        ("generation", json::i(generation)),
        ("surgical_round", json::i(surgical_round)),
        ("max_generation", json::i(MAX_GENERATION)),
        ("max_surgical_rounds", json::i(MAX_SURGICAL_ROUNDS)),
        ("stagnation_tripped", json::b(false)),
        ("directive", json::s(directive)),
    ])
}

/// Records an agent session outcome. When marked failed or killed:
/// - Forces `resumable = false` (Zero-Reuse Failed-Agent Ratchet).
/// - Marks the agent `stopped` and immediately releases ALL file/range locks,
///   area claims, and coordinator leases held by that agent.
pub fn record_outcome(state: &mut State, args: &Value) -> Result<Value, String> {
    const TOOL: &str = "session_outcome";
    let agent_id = need_str(TOOL, args, "agent_id")?;
    let outcome = need_str(TOOL, args, "outcome")?;
    let generation = args.get("generation").and_then(Value::as_i64).unwrap_or(1);
    let surgical_round = args
        .get("surgical_round")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if generation < 1 {
        return Err(format!(
            "{TOOL}: generation must be >= 1 (got {generation})"
        ));
    }
    if surgical_round < 0 {
        return Err(format!(
            "{TOOL}: surgical_round must be >= 0 (got {surgical_round})"
        ));
    }

    let failed = is_failure_outcome(outcome);
    let requested_resumable = args
        .get("resumable")
        .and_then(Value::as_bool)
        .unwrap_or(!failed);
    // Irreversible Zero-Reuse Ratchet: once failed/non-resumable, a session
    // cannot be flipped back to resumable or succeeded.
    let prior_block = blocked_session(state, agent_id)
        .or_else(|| opt_str(args, "conversation_id").and_then(|c| blocked_session(state, c)));
    if let Some(prev) = prior_block {
        if !failed || requested_resumable {
            return Err(format!(
                "{TOOL}: session {:?} is permanently locked out by Zero-Reuse Failed-Agent Ratchet (prior outcome {:?}); cannot record resumable outcome {outcome:?} — spawn a fresh worker",
                prev.agent_id, prev.outcome
            ));
        }
    }
    // Zero-Reuse Ratchet: a failed/killed session can NEVER remain resumable.
    let resumable = if failed { false } else { requested_resumable };
    let resume_block_reason = if !resumable {
        Some(
            opt_str(args, "reason")
                .map(str::to_string)
                .unwrap_or_else(|| {
                    "Zero-Reuse Failed-Agent Ratchet: failed/killed sessions must be terminated and replaced by a clean fresh worker.".into()
                }),
        )
    } else {
        None
    };

    let mut locks_released: i64 = 0;
    let mut lease_released = false;
    let mut claims_released: i64 = 0;
    if failed {
        if let Some(agent) = state.agent_mut(agent_id) {
            agent.status = "stopped".into();
        }
        let released = act_lock::release_agent(state, agent_id);
        locks_released = released
            .get("released")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if locks_released > 0 {
            state.record_event(
                "lock.released",
                json::obj(vec![
                    ("agent_id", json::s(agent_id)),
                    ("bulk", json::b(true)),
                    ("count", json::i(locks_released)),
                    ("reason", json::s(outcome)),
                ]),
            );
        }
        let before_leases = state.leases.len();
        state.leases.retain(|lease| {
            !(lease.lease_name == crate::act_board::COORDINATOR && lease.holder_id == agent_id)
        });
        lease_released = state.leases.len() != before_leases;
        let before_claims = state.claims.len();
        state.claims.retain(|claim| claim.agent_id != agent_id);
        claims_released = (before_claims - state.claims.len()) as i64;
    }

    let now = util::now();
    let rec = SessionRecord {
        agent_id: agent_id.to_string(),
        conversation_id: opt_str(args, "conversation_id").map(str::to_string),
        wave_id: opt_str(args, "wave_id").map(str::to_string),
        generation,
        surgical_round,
        outcome: outcome.to_string(),
        resumable,
        resume_block_reason,
        scope_fingerprint: opt_str(args, "scope_fingerprint").map(str::to_string),
        updated_at: now,
    };
    state.record_event(SESSION_TOPIC, rec.to_value());

    let next_directive = if !failed {
        "ALLOW_SUCCEEDED_CONTINUE"
    } else if surgical_round >= MAX_SURGICAL_ROUNDS || generation >= MAX_GENERATION {
        "SPLIT"
    } else {
        "CLEAN_GEN2"
    };

    let mut reply = vec![
        ("recorded", json::b(true)),
        ("session", rec.to_value()),
        ("resumable", json::b(rec.resumable)),
        ("locks_released", json::i(locks_released)),
        ("lease_released", json::b(lease_released)),
        ("claims_released", json::i(claims_released)),
        ("next_directive", json::s(next_directive)),
    ];
    if next_directive == "SPLIT" {
        reply.push((
            "alternatives",
            json::arr(vec![json::s("SPLIT"), json::s("debugger")]),
        ));
    }
    Ok(json::obj(reply))
}

/// Checks whether `agent_id` / `conversation_id` may be resumed.
pub fn check_resume(state: &State, id_or_conv: &str) -> Value {
    if let Some(rec) = blocked_session(state, id_or_conv) {
        return json::obj(vec![
            ("allowed", json::b(false)),
            ("resumable", json::b(false)),
            ("agent_id", json::s(&rec.agent_id)),
            ("outcome", json::s(&rec.outcome)),
            ("wave_id", json::opt_string(&rec.wave_id)),
            ("generation", json::i(rec.generation)),
            ("surgical_round", json::i(rec.surgical_round)),
            (
                "resume_block_reason",
                json::opt_string(&rec.resume_block_reason),
            ),
            ("directive", json::s("SPAWN_FRESH_WORKER")),
        ]);
    }
    match latest_session(state, id_or_conv) {
        Some(rec) => json::obj(vec![
            ("allowed", json::b(true)),
            ("resumable", json::b(true)),
            ("agent_id", json::s(&rec.agent_id)),
            ("outcome", json::s(&rec.outcome)),
            ("wave_id", json::opt_string(&rec.wave_id)),
            ("generation", json::i(rec.generation)),
            ("surgical_round", json::i(rec.surgical_round)),
        ]),
        None => json::obj(vec![
            ("allowed", json::b(true)),
            ("resumable", json::b(true)),
            ("agent_id", json::s(id_or_conv)),
            ("outcome", json::s("unknown")),
        ]),
    }
}

/// Unified MCP tool handler for `session_outcome`.
pub fn handle_tool(state: &mut State, args: &Value) -> Result<Value, String> {
    const TOOL: &str = "session_outcome";
    let action = opt_str(args, "action").unwrap_or("record");
    match action {
        "record" => record_outcome(state, args),
        "check_resume" => {
            let target = opt_str(args, "agent_id")
                .or_else(|| opt_str(args, "conversation_id"))
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("{TOOL}: agent_id or conversation_id is required for check_resume"))?;
            Ok(check_resume(state, target))
        }
        "check_generation" => {
            let wave_id = need_str(TOOL, args, "wave_id")?;
            let generation = args.get("generation").and_then(Value::as_i64).unwrap_or(1);
            let surgical_round = args
                .get("surgical_round")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if generation < 1 {
                return Err(format!("{TOOL}: generation must be >= 1 (got {generation})"));
            }
            if surgical_round < 0 {
                return Err(format!(
                    "{TOOL}: surgical_round must be >= 0 (got {surgical_round})"
                ));
            }
            let stagnation = StagnationAnswers {
                disk_state_advanced: args.get("disk_state_advanced").and_then(Value::as_bool),
                hypothesis_falsified: args.get("hypothesis_falsified").and_then(Value::as_bool),
                next_move_structurally_different: args
                    .get("next_move_structurally_different")
                    .and_then(Value::as_bool),
            };
            Ok(check_generation_gate(
                state,
                wave_id,
                generation,
                surgical_round,
                opt_str(args, "scope_fingerprint"),
                stagnation,
            ))
        }
        "get" => {
            let target = opt_str(args, "agent_id")
                .or_else(|| opt_str(args, "conversation_id"))
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("{TOOL}: agent_id or conversation_id is required for get"))?;
            Ok(match latest_session(state, target) {
                Some(rec) => json::obj(vec![("found", json::b(true)), ("session", rec.to_value())]),
                None => json::obj(vec![("found", json::b(false)), ("agent_id", json::s(target))]),
            })
        }
        "list" => {
            let wave_filter = opt_str(args, "wave_id");
            let mut latest: std::collections::BTreeMap<String, SessionRecord> =
                std::collections::BTreeMap::new();
            for rec in session_events(state) {
                if wave_filter.is_some_and(|w| rec.wave_id.as_deref() != Some(w)) {
                    continue;
                }
                let keep_blocked = latest
                    .get(&rec.agent_id)
                    .is_some_and(|prev| !prev.resumable && rec.resumable);
                if !keep_blocked {
                    latest.insert(rec.agent_id.clone(), rec);
                }
            }
            let rows: Vec<Value> = latest.values().map(SessionRecord::to_value).collect();
            let count = rows.len() as i64;
            Ok(json::obj(vec![
                ("sessions", json::arr(rows)),
                ("count", json::i(count)),
            ]))
        }
        other => Err(format!(
            "{TOOL}: unknown action {other:?} (expected record, check_resume, check_generation, get, or list)"
        )),
    }
}

fn opt_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    match v.get(key) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
        _ => None,
    }
}

fn need_str<'a>(tool: &str, v: &'a Value, key: &str) -> Result<&'a str, String> {
    opt_str(v, key).ok_or_else(|| format!("{tool}: {key} is required"))
}
