//! Agent registration, heartbeat, lineage, and reap.

use crate::act_lock;
use crate::db::{Agent, Descendant, Lineage, State};
use crate::json::{self, Value};
use crate::util;
use std::collections::HashSet;
use std::path::Path;

pub const MAX_AGENTS: i64 = 10_000;
pub const HEARTBEAT_INTERVAL: i64 = 30;

/// The longest agent ID `register_agent` accepts, in characters.
pub const MAX_AGENT_ID_CHARS: usize = 256;

/// Hard coordinator lineage depth cap: `D0 -> D1 -> D2 -> STOP`.
/// Root agents sit at depth 0, direct children at depth 1, grandchildren at
/// depth 2; any deeper delegation is rejected.
pub const MAX_COORDINATOR_DEPTH: usize = 2;

/// Agent IDs end up in other agents' context (lock-denied messages, trees,
/// lists), so `register_agent` refuses one that is longer than
/// `MAX_AGENT_ID_CHARS` or holds a control character or line break. Any
/// other character is allowed, as before.
pub fn check_agent_id(field: &str, id: &str) -> Result<(), String> {
    if id.trim().is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    let count = id.chars().count();
    if count > MAX_AGENT_ID_CHARS {
        return Err(format!(
            "{field} is {count} characters long; the limit is {MAX_AGENT_ID_CHARS}. Use a shorter ID"
        ));
    }
    if let Some((at, ch)) = id
        .chars()
        .enumerate()
        .find(|(_, ch)| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
    {
        return Err(format!(
            "{field} contains a control character or line break (U+{:04X} at character {}); an agent ID must be one line of printable text. Remove it and register again",
            ch as u32,
            at + 1
        ));
    }
    if id.contains("..") || id.contains('\\') || id.starts_with('/') {
        return Err(format!(
            "{field} contains a disallowed path traversal or root prefix ({id:?}); use a plain agent identifier"
        ));
    }
    Ok(())
}

/// `check_agent_id` for the IDs a `register_agent` call names.
pub fn check_agent_ids(args: &Value) -> Result<(), String> {
    check_all_agent_ids("register_agent", args)
}

/// Validates every agent-identifier field across all CoordinationHub tools and CLI
/// commands so path traversal (`..`), slashes/backslashes, and control characters
/// are rejected uniformly (not only on `register_agent`).
pub fn check_all_agent_ids(tool: &str, args: &Value) -> Result<(), String> {
    const FIELDS: &[&str] = &[
        "agent_id",
        "parent_id",
        "from_agent",
        "to_agent",
        "owner",
        "claimed_by",
        "locked_by",
        "reporter",
        "reviewer",
        "worker_id",
        "target_agent",
    ];
    for field in FIELDS {
        if let Some(id) = args.get(field).and_then(Value::as_str) {
            if tool != "register_agent" && id.is_empty() {
                continue;
            }
            check_agent_id(field, id)
                .map_err(|err| format!("Input validation error: {tool}: {err}"))?;
        }
    }
    Ok(())
}

/// Deepest historical depth recorded for `agent_id` in `state.descendants`.
/// Persists across deregistration and re-parenting so an agent spawned at
/// depth 2 cannot lower its depth by reparenting to a shallower ancestor or
/// by having its parent deregistered.
fn recorded_depth(state: &State, agent_id: &str) -> usize {
    state
        .descendants
        .iter()
        .filter(|row| row.descendant_id == agent_id)
        .map(|row| row.depth.max(0) as usize)
        .max()
        .unwrap_or(0)
}

/// Enforces `max_coordinator_depth: 2` (`D0 -> D1 -> D2 -> STOP`) and strict
/// acyclicity on `register_agent` whenever `parent_id` is supplied:
/// - empty `parent_id`, self-parenting, cycles, and unregistered/dangling
///   ancestors are rejected cleanly;
/// - reparenting an existing agent to a shallower depth is rejected;
/// - any resulting depth > `MAX_COORDINATOR_DEPTH` (including pushing active
///   descendants of a re-parented agent deeper than 2, or spawning beneath an
///   agent whose historical depth was already 2) is rejected cleanly.
pub fn check_parent_lineage(
    state: &State,
    agent_id: &str,
    parent_id: Option<&str>,
) -> Result<(), String> {
    let Some(parent) = parent_id else {
        return Ok(());
    };
    if parent.is_empty() {
        return Err(
            "register_agent: parent_id is empty; omit parent_id for a root agent (depth 0)".into(),
        );
    }
    if parent == agent_id {
        return Err(format!(
            "register_agent: agent {agent_id:?} cannot be its own parent (self-parenting cycle); omit parent_id for a root agent or name a registered ancestor at depth < {MAX_COORDINATOR_DEPTH}"
        ));
    }
    let mut depth: usize = 1;
    let mut seen: HashSet<&str> = HashSet::from([agent_id]);
    let mut cursor = parent;
    loop {
        if !seen.insert(cursor) {
            if cursor == agent_id {
                return Err(format!(
                    "register_agent: setting parent_id {parent:?} on {agent_id:?} would create a lineage cycle; lineage must be acyclic (D0 -> D1 -> D2 -> STOP)"
                ));
            }
            return Err(format!(
                "register_agent: parent chain from {parent:?} contains a cycle at {cursor:?}; lineage must be acyclic (D0 -> D1 -> D2 -> STOP)"
            ));
        }
        let Some(row) = state.agent(cursor) else {
            if cursor == parent {
                return Err(format!(
                    "register_agent: parent_id {parent:?} is not registered; register {parent:?} first or omit parent_id for a root agent"
                ));
            }
            return Err(format!(
                "register_agent: parent chain from {parent:?} references unregistered ancestor {cursor:?}; register ancestors before spawning children"
            ));
        };
        match row.parent_id.as_deref() {
            None => break,
            Some(next) => {
                depth += 1;
                cursor = next;
            }
        }
    }
    let effective_depth = depth.max(recorded_depth(state, parent) + 1);
    let prior_depth = recorded_depth(state, agent_id);
    if prior_depth > 0 && effective_depth < prior_depth {
        return Err(format!(
            "register_agent: cannot re-parent {agent_id:?} from depth {prior_depth} to shallower depth {effective_depth}; lineage depth cannot be lowered"
        ));
    }
    let below = active_subtree_height(state, agent_id);
    if effective_depth + below > MAX_COORDINATOR_DEPTH {
        if below == 0 {
            return Err(format!(
                "register_agent: max_coordinator_depth is {MAX_COORDINATOR_DEPTH} (D0 -> D1 -> D2 -> STOP); registering {agent_id:?} under {parent:?} would reach depth {effective_depth}. Spawn from a shallower coordinator instead"
            ));
        }
        return Err(format!(
            "register_agent: max_coordinator_depth is {MAX_COORDINATOR_DEPTH} (D0 -> D1 -> D2 -> STOP); re-parenting {agent_id:?} under {parent:?} (depth {effective_depth}) would push active descendants to depth {}",
            effective_depth + below
        ));
    }
    Ok(())
}

/// Maximum distance from `root_id` to any active or reaped (revivable)
/// descendant currently linked beneath it. Used to prevent re-parenting an
/// existing coordinator from pushing its live or revivable children past
/// `MAX_COORDINATOR_DEPTH`.
fn active_subtree_height(state: &State, root_id: &str) -> usize {
    let mut seen: HashSet<&str> = HashSet::from([root_id]);
    let mut frontier: Vec<&str> = vec![root_id];
    let mut height = 0_usize;
    while !frontier.is_empty() && height <= MAX_COORDINATOR_DEPTH + 4 {
        let mut next: Vec<&str> = Vec::new();
        for agent in &state.agents {
            let live_or_revivable = agent.status == "active"
                || (agent.status == "stopped"
                    && last_lifecycle(state, &agent.agent_id) == Some("agent.reaped"));
            if !live_or_revivable {
                continue;
            }
            let Some(parent) = agent.parent_id.as_deref() else {
                continue;
            };
            if frontier.contains(&parent) && seen.insert(agent.agent_id.as_str()) {
                next.push(agent.agent_id.as_str());
            }
        }
        if next.is_empty() {
            break;
        }
        height += 1;
        frontier = next;
    }
    height
}

// One parameter per `register_agent` argument plus the engine's context values.
#[allow(clippy::too_many_arguments)]
pub fn register(
    state: &mut State,
    agent_id: &str,
    parent_id: Option<&str>,
    worktree: &str,
    raw_ide_id: Option<&str>,
    ide_vendor: Option<&str>,
    graph_loaded: bool,
    coordination_url: &str,
) -> Value {
    let now = util::now();
    let pid = util::pid();
    if let Some(blocked) = crate::ratchet::blocked_session(state, agent_id) {
        return json::obj(vec![
            ("registered", json::b(false)),
            ("agent_id", json::s(agent_id)),
            ("reason", json::s("zero_reuse_ratchet")),
            ("resumable", json::b(false)),
            ("outcome", json::s(&blocked.outcome)),
            (
                "resume_block_reason",
                json::opt_string(&blocked.resume_block_reason),
            ),
            (
                "error",
                json::s(blocked.resume_block_reason.unwrap_or_else(|| {
                    "Zero-Reuse Failed-Agent Ratchet: failed session cannot be resumed".into()
                })),
            ),
        ]);
    }
    if let Some(existing) = state.agent(agent_id) {
        if existing.status == "active" && existing.pid != pid {
            let mut refused = json::obj(vec![
                ("registered", json::b(false)),
                ("agent_id", json::s(agent_id)),
                ("reason", json::s("collision")),
                ("existing_pid", json::i(existing.pid)),
            ]);
            if let Value::Object(pairs) = &mut refused {
                for (key, value) in restart_fields(state, agent_id, now) {
                    pairs.push((key.to_string(), value));
                }
            }
            return refused;
        }
    } else {
        let active = state
            .agents
            .iter()
            .filter(|agent| agent.status == "active")
            .count() as i64;
        if active >= MAX_AGENTS {
            return json::obj(vec![
                ("registered", json::b(false)),
                ("agent_id", json::s(agent_id)),
                ("reason", json::s("max_agents_reached")),
                ("max_agents", json::i(MAX_AGENTS)),
                ("active_count", json::i(active)),
            ]);
        }
    }
    if let Some(agent) = state.agent_mut(agent_id) {
        agent.parent_id = parent_id.map(|s| s.to_string());
        agent.worktree_root = worktree.to_string();
        agent.pid = pid;
        agent.last_heartbeat = now;
        agent.status = "active".into();
        if raw_ide_id.is_some() {
            agent.raw_ide_id = raw_ide_id.map(|s| s.to_string());
        }
        if ide_vendor.is_some() {
            agent.ide_vendor = ide_vendor.map(|s| s.to_string());
        }
    } else {
        state.agents.push(Agent {
            agent_id: agent_id.to_string(),
            parent_id: parent_id.map(|s| s.to_string()),
            worktree_root: worktree.to_string(),
            pid,
            started_at: now,
            last_heartbeat: now,
            status: "active".into(),
            raw_ide_id: raw_ide_id.map(|s| s.to_string()),
            ide_vendor: ide_vendor.map(|s| s.to_string()),
            stop_requested_at: None,
        });
    }
    if let Some(parent) = parent_id {
        record_descendants(state, agent_id, parent, now);
        // Propagate new ancestor depths to any existing descendants of
        // `agent_id` so re-parenting `d0 -> r0` also updates `d1`'s recorded
        // depth (preventing a later deregister of `d0` from letting `d1` spawn).
        propagate_descendants(state, agent_id, now);
        if !state
            .lineage
            .iter()
            .any(|row| row.parent_id == parent && row.child_id == agent_id)
        {
            state.lineage.push(Lineage {
                parent_id: parent.to_string(),
                child_id: agent_id.to_string(),
                spawned_at: now,
            });
        }
    }
    state.record_event(
        "agent.registered",
        json::obj(vec![
            ("agent_id", json::s(agent_id)),
            (
                "parent_id",
                match parent_id {
                    Some(id) => json::s(id),
                    None => json::null(),
                },
            ),
        ]),
    );
    context_bundle(
        state,
        agent_id,
        parent_id,
        worktree,
        graph_loaded,
        coordination_url,
    )
}

fn record_descendants(state: &mut State, agent_id: &str, parent_id: &str, now: f64) {
    let known = state
        .descendants
        .iter()
        .any(|row| row.descendant_id == agent_id);
    let mut stack = vec![(parent_id.to_string(), 1_i64)];
    let mut seen = HashSet::new();
    while let Some((ancestor, depth)) = stack.pop() {
        if !seen.insert(ancestor.clone()) {
            continue;
        }
        if !known
            || !state
                .descendants
                .iter()
                .any(|row| row.ancestor_id == ancestor && row.descendant_id == agent_id)
        {
            state.descendants.push(Descendant {
                ancestor_id: ancestor.clone(),
                descendant_id: agent_id.to_string(),
                depth,
                registered_at: now,
            });
        }
        if let Some(agent) = state.agents.iter().find(|agent| agent.agent_id == ancestor) {
            if let Some(next) = agent.parent_id.clone() {
                stack.push((next, depth + 1));
            }
        }
    }
}

/// Record updated ancestor depths for every existing descendant of `root_id`.
fn propagate_descendants(state: &mut State, root_id: &str, now: f64) {
    let mut seen: HashSet<String> = HashSet::from([root_id.to_string()]);
    let mut frontier: Vec<String> = vec![root_id.to_string()];
    let mut pairs: Vec<(String, String)> = Vec::new();
    while !frontier.is_empty() && pairs.len() <= MAX_AGENTS as usize {
        let mut next: Vec<String> = Vec::new();
        for agent in &state.agents {
            let Some(parent) = agent.parent_id.as_deref() else {
                continue;
            };
            if frontier.iter().any(|f| f == parent) && seen.insert(agent.agent_id.clone()) {
                pairs.push((agent.agent_id.clone(), parent.to_string()));
                next.push(agent.agent_id.clone());
            }
        }
        frontier = next;
    }
    for (child, parent) in pairs {
        record_descendants(state, &child, &parent, now);
    }
}

/// 1.4.0: what an agent coming back after a restart needs, so it makes no
/// further calls: its own live locks (`held_locks`) and its unread
/// messages (`unread_messages`, and the newest `REGISTER_MESSAGES` of them
/// in `messages`, left unread). Each is present only when there is
/// something to show, so a fresh registration replies as 0.8.0 did.
fn restart_fields(state: &State, agent_id: &str, now: f64) -> Vec<(&'static str, Value)> {
    let mut bundle = Vec::new();
    let held: Vec<Value> = state
        .locks
        .iter()
        .filter(|lock| lock.locked_by == agent_id && now < lock.locked_at + lock.lock_ttl)
        .map(|lock| {
            json::obj(vec![
                ("document_path", json::s(&lock.document_path)),
                ("lock_type", json::s(&lock.lock_type)),
                ("region_start", json::opt_i(lock.region_start)),
                ("region_end", json::opt_i(lock.region_end)),
                ("expires_at", json::f(lock.locked_at + lock.lock_ttl)),
            ])
        })
        .collect();
    if !held.is_empty() {
        bundle.push(("held_locks", json::arr(held)));
    }
    let unread = state
        .messages
        .iter()
        .filter(|row| row.to_agent_id == agent_id && row.read_at.is_none())
        .count() as i64;
    if unread > 0 {
        let shown =
            crate::act_board::get_messages(state, agent_id, true, REGISTER_MESSAGES, None, None);
        bundle.push(("unread_messages", json::i(unread)));
        bundle.push((
            "messages",
            shown
                .get("messages")
                .cloned()
                .unwrap_or_else(|| json::arr(vec![])),
        ));
    }
    bundle
}

/// The newest unread messages a registration reply shows (they stay
/// unread; `manage_messages` reads the rest and marks them).
pub const REGISTER_MESSAGES: i64 = 10;

pub fn context_bundle(
    state: &State,
    agent_id: &str,
    parent_id: Option<&str>,
    worktree: &str,
    graph_loaded: bool,
    coordination_url: &str,
) -> Value {
    let now = util::now();
    let agents = list_rows(state, true, 600.0, false);
    let active_locks: Vec<Value> = state
        .locks
        .iter()
        .filter(|lock| now < lock.locked_at + lock.lock_ttl)
        .map(|lock| {
            json::obj(vec![
                ("document_path", json::s(&lock.document_path)),
                ("locked_by", json::s(&lock.locked_by)),
                ("expires_at", json::f(lock.locked_at + lock.lock_ttl)),
            ])
        })
        .collect();
    let mut notes: Vec<&crate::db::Notification> = state
        .notifications
        .iter()
        .filter(|row| row.created_at > now - 300.0)
        .collect();
    notes.sort_by(|a, b| {
        b.created_at
            .partial_cmp(&a.created_at)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    notes.truncate(20);
    let pending = notes
        .into_iter()
        .map(|row| {
            json::obj(vec![
                ("document_path", json::s(&row.document_path)),
                ("change_type", json::s(&row.change_type)),
                ("agent_id", json::s(&row.agent_id)),
                ("created_at", json::f(row.created_at)),
            ])
        })
        .collect();
    let registered = match agents.get("agents").and_then(Value::as_array) {
        Some(items) => json::arr(
            items
                .iter()
                .map(|row| {
                    json::obj(vec![
                        (
                            "agent_id",
                            json::s(row.get("agent_id").and_then(Value::as_str).unwrap_or("")),
                        ),
                        (
                            "status",
                            json::s(row.get("status").and_then(Value::as_str).unwrap_or("")),
                        ),
                        (
                            "last_heartbeat",
                            row.get("last_heartbeat").cloned().unwrap_or(json::null()),
                        ),
                    ])
                })
                .collect(),
        ),
        None => json::arr(vec![]),
    };
    let mut bundle = vec![
        ("agent_id", json::s(agent_id)),
        ("parent_id", json::opt_str(parent_id)),
        ("worktree_root", json::s(worktree)),
        ("registered_agents", registered),
        ("active_locks", json::arr(active_locks)),
        ("pending_notifications", json::arr(pending)),
        ("coordination_url", json::s(coordination_url)),
        ("graph_loaded", json::b(graph_loaded)),
    ];
    if let Some(resp) = state
        .responsibilities
        .iter()
        .find(|row| row.agent_id == agent_id)
    {
        let responsibilities = resp
            .responsibilities
            .as_deref()
            .and_then(|raw| json::parse_stored(raw).ok())
            .unwrap_or_else(|| json::arr(vec![]));
        bundle.push(("responsibilities", responsibilities));
        bundle.push(("role", json::opt_string(&resp.role)));
        bundle.push(("graph_agent_id", json::opt_string(&resp.graph_agent_id)));
        bundle.push(("current_task", json::opt_string(&resp.current_task)));
    }
    let owned: Vec<Value> = state
        .ownership
        .iter()
        .filter(|row| row.assigned_agent_id == agent_id)
        .map(|row| json::s(&row.document_path))
        .collect();
    if !owned.is_empty() {
        bundle.push(("owned_files", json::arr(owned)));
    }
    bundle.extend(restart_fields(state, agent_id, now));
    bundle.push(("descendants_status", descendants_status(state, agent_id)));
    json::obj(bundle)
}

/// The agents below `ancestor`, read from the agents' current `parent_id`
/// links. The `descendants` rows are written when an agent registers and
/// are never rewritten, so after a deregistration or reap re-parents
/// children they still name the old ancestor and the old depths; walking
/// the live links gives each moved agent its new place.
fn descendants_status(state: &State, ancestor: &str) -> Value {
    let mut rows: Vec<(i64, String)> = Vec::new();
    let mut seen = HashSet::from([ancestor.to_string()]);
    let mut frontier = vec![ancestor.to_string()];
    let mut depth = 0_i64;
    while !frontier.is_empty() && depth < 100 {
        depth += 1;
        let mut next = Vec::new();
        for agent in &state.agents {
            let Some(parent) = agent.parent_id.as_deref() else {
                continue;
            };
            if frontier.iter().any(|id| id == parent) && seen.insert(agent.agent_id.clone()) {
                rows.push((depth, agent.agent_id.clone()));
                next.push(agent.agent_id.clone());
            }
        }
        frontier = next;
    }
    rows.sort();
    json::arr(
        rows.into_iter()
            .map(|(depth, descendant)| {
                let agent = state.agent(&descendant);
                let task = state
                    .responsibilities
                    .iter()
                    .find(|resp| resp.agent_id == descendant)
                    .and_then(|resp| resp.current_task.clone());
                json::obj(vec![
                    ("depth", json::i(depth)),
                    ("agent_id", json::s(&descendant)),
                    (
                        "status",
                        json::s(agent.map(|a| a.status.as_str()).unwrap_or("unknown")),
                    ),
                    (
                        "last_heartbeat",
                        agent
                            .map(|a| json::f(a.last_heartbeat))
                            .unwrap_or(json::null()),
                    ),
                    ("current_task", json::opt_string(&task)),
                ])
            })
            .collect(),
    )
}

pub fn heartbeat(state: &mut State, agent_id: &str) -> Value {
    let now = util::now();
    if let Some(blocked) = crate::ratchet::blocked_session(state, agent_id) {
        return json::obj(vec![
            ("updated", json::b(false)),
            ("next_heartbeat_in", json::i(HEARTBEAT_INTERVAL)),
            ("reason", json::s("zero_reuse_ratchet")),
            ("resumable", json::b(false)),
            ("outcome", json::s(&blocked.outcome)),
            (
                "resume_block_reason",
                json::opt_string(&blocked.resume_block_reason),
            ),
        ]);
    }
    let status = state.agent(agent_id).map(|agent| agent.status.clone());
    match status.as_deref() {
        Some("active") => beat(state, agent_id, now, false),
        // The reaper marked this agent stopped after a quiet spell (a long
        // build, say); a heartbeat shows it is alive, so it is active again,
        // unless reviving it would exceed `max_coordinator_depth`.
        Some("stopped") if last_lifecycle(state, agent_id) == Some("agent.reaped") => {
            let parent = state.agent(agent_id).and_then(|a| a.parent_id.clone());
            if let Err(err) = check_parent_lineage(state, agent_id, parent.as_deref()) {
                return json::obj(vec![
                    ("updated", json::b(false)),
                    ("agent_id", json::s(agent_id)),
                    ("reason", json::s("max_coordinator_depth")),
                    ("error", json::s(err)),
                ]);
            }
            if let Some(agent) = state.agent_mut(agent_id) {
                agent.status = "active".into();
            }
            state.record_event(
                "agent.revived",
                json::obj(vec![("agent_id", json::s(agent_id))]),
            );
            beat(state, agent_id, now, true)
        }
        Some(other) => json::obj(vec![
            ("updated", json::b(false)),
            ("next_heartbeat_in", json::i(HEARTBEAT_INTERVAL)),
            ("reason", json::s(format!("agent_{other}"))),
        ]),
        None => json::obj(vec![
            ("updated", json::b(false)),
            ("next_heartbeat_in", json::i(HEARTBEAT_INTERVAL)),
            ("reason", json::s("not_registered")),
        ]),
    }
}

/// A heartbeat from a live agent: refresh it and its claims, renew its
/// locks that have less than half their TTL left, and report what needs
/// attention. The lock keys appear only when there is something to say.
fn beat(state: &mut State, agent_id: &str, now: f64, revived: bool) -> Value {
    if let Some(agent) = state.agent_mut(agent_id) {
        agent.last_heartbeat = now;
    }
    refresh_claims(state, agent_id, now);
    let (renewed, soon) = act_lock::renew(state, agent_id, now, HEARTBEAT_INTERVAL as f64);
    // Rows that ran out before this heartbeat become lapses, reported below.
    act_lock::take_locks(state, now, |lock| {
        lock.locked_by == agent_id && lock.locked_at + lock.lock_ttl <= now
    });
    let gone = act_lock::lapses(state, agent_id);
    let mut pairs = vec![
        ("updated", json::b(true)),
        ("next_heartbeat_in", json::i(HEARTBEAT_INTERVAL)),
    ];
    if revived {
        pairs.push(("revived", json::b(true)));
    }
    if renewed > 0 {
        pairs.push(("locks_renewed", json::i(renewed)));
    }
    if !soon.is_empty() {
        pairs.push(("locks_expiring", json::arr(soon)));
    }
    if !gone.is_empty() {
        pairs.push((
            "locks_expired",
            json::arr(gone.iter().map(act_lock::Lapse::to_value).collect()),
        ));
        pairs.push((
            "hint",
            json::s("these locks ran out before a heartbeat renewed them; acquire_lock again to keep editing, or release_lock to clear the warning"),
        ));
    }
    json::obj(pairs)
}

/// The latest of `agent.registered`, `agent.deregistered`, `agent.reaped`
/// and `agent.revived` for this agent, from the event journal.
pub fn last_lifecycle(state: &State, agent_id: &str) -> Option<&'static str> {
    let needle = json::dumps(&json::s(agent_id));
    for event in state.hub_events.iter().rev() {
        let topic = match event.topic.as_str() {
            "agent.registered" => "agent.registered",
            "agent.deregistered" => "agent.deregistered",
            "agent.reaped" => "agent.reaped",
            "agent.revived" => "agent.revived",
            _ => continue,
        };
        if !event.payload.contains(&needle) {
            continue;
        }
        let Ok(payload) = json::parse_stored(&event.payload) else {
            continue;
        };
        if payload.get("agent_id").and_then(Value::as_str) == Some(agent_id) {
            return Some(topic);
        }
    }
    None
}

/// Agents that `list_agents` hides by default although they never
/// deregistered: active with a heartbeat older than `stale_timeout`, or
/// marked stopped by the reaper. Most are busy in a long build.
pub fn quiet_agents(state: &State, stale_timeout: f64) -> Vec<String> {
    let cutoff = util::now() - stale_timeout;
    state
        .agents
        .iter()
        .filter(|agent| match agent.status.as_str() {
            "active" => agent.last_heartbeat < cutoff,
            "stopped" => last_lifecycle(state, &agent.agent_id) == Some("agent.reaped"),
            _ => false,
        })
        .map(|agent| agent.agent_id.clone())
        .collect()
}

/// Tools whose `agent_id` (or `from_agent_id`) names the agent making the
/// call, as opposed to the agent the call is about (`get_agent_status`,
/// `list_locks`, `admin_locks` and the like).
pub const CALLER_TOOLS: &[&str] = &[
    "acquire_lock",
    "release_lock",
    "refresh_lock",
    "broadcast",
    "acknowledge_broadcast",
    "notify_change",
    "get_notifications",
    "manage_messages",
    "send_message",
    "manage_work_intents",
    "acknowledge_handoff",
    "wait_for_handoff",
    "acquire_coordinator_lease",
    "manage_leases",
    "hand_back",
    "seal_put",
    "plan_set",
    "plan_supersede",
    "seam_defect",
    "who",
];

/// The agent a call names as its caller, when the tool counts as a sign of
/// life (see `CALLER_TOOLS`).
pub fn caller_of<'a>(tool: &str, args: &'a Value) -> Option<&'a str> {
    if !CALLER_TOOLS.contains(&tool) {
        return None;
    }
    [
        "agent_id",
        "from_agent_id",
        "caller_agent_id",
        "reporter_agent",
    ]
    .iter()
    .find_map(|key| args.get(key).and_then(Value::as_str))
    .filter(|id| !id.is_empty())
}

/// Count a call as a heartbeat: an agent that is known and active has its
/// last-seen time moved to now; one the reaper stopped for being quiet is
/// active again. Locks are not renewed (only `heartbeat` does that).
/// Returns whether anything changed.
pub fn touch(state: &mut State, agent_id: &str) -> bool {
    let now = util::now();
    match state
        .agent(agent_id)
        .map(|agent| agent.status.clone())
        .as_deref()
    {
        Some("active") => {
            if let Some(agent) = state.agent_mut(agent_id) {
                agent.last_heartbeat = now;
            }
            true
        }
        Some("stopped") if last_lifecycle(state, agent_id) == Some("agent.reaped") => {
            let parent = state.agent(agent_id).and_then(|a| a.parent_id.clone());
            if check_parent_lineage(state, agent_id, parent.as_deref()).is_err() {
                return false;
            }
            if let Some(agent) = state.agent_mut(agent_id) {
                agent.status = "active".into();
                agent.last_heartbeat = now;
            }
            state.record_event(
                "agent.revived",
                json::obj(vec![("agent_id", json::s(agent_id))]),
            );
            true
        }
        _ => false,
    }
}

/// "42 min", "3 h 05 min", "50 s": how long an agent has been quiet.
pub fn quiet_text(seconds: f64) -> String {
    let secs = seconds.max(0.0) as i64;
    if secs < 120 {
        format!("{secs} s")
    } else if secs < 7200 {
        format!("{} min", secs / 60)
    } else {
        format!("{} h {:02} min", secs / 3600, (secs % 3600) / 60)
    }
}

/// The agents that have gone quiet, most quiet first: `{agent_id, quiet_for_s,
/// quiet_for}` with `quiet_for` read as "no call for 42 min".
pub fn quiet_rows(state: &State, stale_timeout: f64) -> Vec<Value> {
    let now = util::now();
    let mut rows: Vec<(f64, String)> = quiet_agents(state, stale_timeout)
        .into_iter()
        .filter_map(|id| state.agent(&id).map(|a| (now - a.last_heartbeat, id)))
        .collect();
    rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    rows.into_iter()
        .map(|(secs, id)| {
            json::obj(vec![
                ("agent_id", json::s(id)),
                ("quiet_for_s", json::i(secs.max(0.0) as i64)),
                (
                    "quiet_for",
                    json::s(format!("no call for {}", quiet_text(secs))),
                ),
            ])
        })
        .collect()
}

fn refresh_claims(state: &mut State, agent_id: &str, now: f64) {
    for claim in &mut state.claims {
        if claim.agent_id == agent_id {
            claim.expires_at = now + claim.ttl;
        }
    }
}

pub fn deregister(state: &mut State, agent_id: &str) -> Value {
    let parent_id = state
        .agent(agent_id)
        .and_then(|agent| agent.parent_id.clone());
    let mut effective: Option<String> = None;
    let mut cursor = parent_id.clone();
    let mut seen = HashSet::from([agent_id.to_string()]);
    while let Some(current) = cursor {
        if !seen.insert(current.clone()) {
            break;
        }
        match state.agent(&current) {
            Some(agent) if agent.status == "active" => {
                effective = Some(current);
                break;
            }
            Some(agent) => cursor = agent.parent_id.clone(),
            None => break,
        }
    }
    if let Some(agent) = state.agent_mut(agent_id) {
        agent.status = "stopped".into();
    }
    let children: Vec<String> = state
        .agents
        .iter()
        .filter(|agent| agent.parent_id.as_deref() == Some(agent_id) && agent.status == "active")
        .map(|agent| agent.agent_id.clone())
        .collect();
    let orphaned = children.len() as i64;
    for child in &children {
        if let Some(agent) = state.agent_mut(child) {
            agent.parent_id = effective.clone();
        }
        state
            .lineage
            .retain(|row| !(row.parent_id == agent_id && row.child_id == *child));
    }
    let locks = act_lock::release_agent(state, agent_id);
    let released = locks.get("released").and_then(Value::as_i64).unwrap_or(0);
    let expired = locks.get("expired").cloned();
    if released > 0 {
        state.record_event(
            "lock.released",
            json::obj(vec![
                ("agent_id", json::s(agent_id)),
                ("bulk", json::b(true)),
                ("count", json::i(released)),
            ]),
        );
    }
    let lease_released = release_lease(state, agent_id);
    if lease_released {
        state.record_event(
            "lease.released",
            json::obj(vec![
                ("lease_name", json::s(crate::act_board::COORDINATOR)),
                ("holder_id", json::s(agent_id)),
            ]),
        );
    }
    release_claims(state, agent_id);
    state.record_event(
        "agent.deregistered",
        json::obj(vec![("agent_id", json::s(agent_id))]),
    );
    let mut reply = vec![
        ("deregistered", json::b(true)),
        ("children_orphaned", json::i(orphaned)),
        ("locks_released", json::i(released)),
    ];
    // Locks whose TTL ran out before this call: not released, since the
    // agent no longer held them, but listed so the agent knows.
    if let Some(expired) = expired {
        reply.push(("locks_expired", expired));
    }
    reply.push(("lease_released", json::b(lease_released)));
    json::obj(reply)
}

/// Drops the coordinator lease when this agent holds it, as 0.8.0's
/// deregistration does. The name must be the stored one,
/// `COORDINATOR_LEADER`; matching `"coordinator"` left the lease held.
fn release_lease(state: &mut State, agent_id: &str) -> bool {
    let before = state.leases.len();
    state.leases.retain(|lease| {
        !(lease.lease_name == crate::act_board::COORDINATOR && lease.holder_id == agent_id)
    });
    before != state.leases.len()
}

fn release_claims(state: &mut State, agent_id: &str) {
    let gone: Vec<(String, String)> = state
        .claims
        .iter()
        .filter(|claim| claim.agent_id == agent_id)
        .map(|claim| (claim.area.clone(), claim.agent_id.clone()))
        .collect();
    state.claims.retain(|claim| claim.agent_id != agent_id);
    let now = util::now();
    for (area, from) in gone {
        let id = state.next("claim_events");
        state.claim_events.push(crate::db::ClaimEvent {
            id,
            area,
            from_agent_id: Some(from),
            to_agent_id: None,
            action: "released".into(),
            at: now,
        });
    }
}

pub fn list_rows(
    state: &State,
    active_only: bool,
    stale_timeout: f64,
    include_stale: bool,
) -> Value {
    let now = util::now();
    let cutoff = now - stale_timeout;
    let filter_stale = active_only && !include_stale;
    let mut rows: Vec<&Agent> = state
        .agents
        .iter()
        .filter(|agent| {
            if active_only && filter_stale {
                agent.status == "active" && agent.last_heartbeat >= cutoff
            } else if active_only {
                agent.status == "active"
            } else {
                true
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        b.last_heartbeat
            .partial_cmp(&a.last_heartbeat)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let agents = rows
        .into_iter()
        .map(|agent| {
            json::obj(vec![
                ("agent_id", json::s(&agent.agent_id)),
                ("parent_id", json::opt_string(&agent.parent_id)),
                ("worktree_root", json::s(&agent.worktree_root)),
                ("pid", json::i(agent.pid)),
                ("started_at", json::f(agent.started_at)),
                ("last_heartbeat", json::f(agent.last_heartbeat)),
                ("status", json::s(&agent.status)),
                ("raw_ide_id", json::opt_string(&agent.raw_ide_id)),
                ("ide_vendor", json::opt_string(&agent.ide_vendor)),
                (
                    "stop_requested_at",
                    match agent.stop_requested_at {
                        Some(n) => json::f(n),
                        None => json::null(),
                    },
                ),
                (
                    "stale",
                    json::b((now - agent.last_heartbeat) > stale_timeout),
                ),
            ])
        })
        .collect();
    json::obj(vec![("agents", json::arr(agents))])
}

pub fn reap_stale(state: &mut State, timeout: f64) -> Value {
    let now = util::now();
    let cutoff = now - timeout;
    let stale: Vec<(String, Option<String>)> = state
        .agents
        .iter()
        .filter(|agent| agent.status == "active" && agent.last_heartbeat < cutoff)
        .map(|agent| (agent.agent_id.clone(), agent.parent_id.clone()))
        .collect();
    let mut reaped = 0_i64;
    let mut orphaned = 0_i64;
    for (agent_id, parent_id) in stale {
        let still = state
            .agent(&agent_id)
            .map(|agent| agent.status == "active" && agent.last_heartbeat < cutoff)
            .unwrap_or(false);
        if !still {
            continue;
        }
        if let Some(agent) = state.agent_mut(&agent_id) {
            agent.status = "stopped".into();
        }
        // Lets a later heartbeat tell a quiet agent from a deregistered one.
        state.record_event(
            "agent.reaped",
            json::obj(vec![("agent_id", json::s(&agent_id))]),
        );
        reaped += 1;
        let children: Vec<String> = state
            .agents
            .iter()
            .filter(|agent| {
                agent.parent_id.as_deref() == Some(agent_id.as_str()) && agent.status == "active"
            })
            .map(|agent| agent.agent_id.clone())
            .collect();
        for child in children {
            if let Some(agent) = state.agent_mut(&child) {
                agent.parent_id = parent_id.clone();
            }
            state
                .lineage
                .retain(|row| !(row.parent_id == agent_id && row.child_id == child));
            orphaned += 1;
        }
        release_claims(state, &agent_id);
    }
    json::obj(vec![
        ("reaped", json::i(reaped)),
        ("orphaned_children", json::i(orphaned)),
    ])
}

pub fn relations(state: &State, agent_id: &str, mode: &str) -> Value {
    if mode == "siblings" {
        let siblings = siblings(state, agent_id);
        return json::obj(vec![
            ("mode", json::s("siblings")),
            ("agent_id", json::s(agent_id)),
            ("siblings", json::arr(siblings)),
        ]);
    }
    lineage(state, agent_id)
}

pub fn siblings(state: &State, agent_id: &str) -> Vec<Value> {
    let Some(parent) = state
        .agent(agent_id)
        .and_then(|agent| agent.parent_id.clone())
    else {
        return Vec::new();
    };
    state
        .agents
        .iter()
        .filter(|agent| {
            agent.parent_id.as_deref() == Some(parent.as_str())
                && agent.status == "active"
                && agent.agent_id != agent_id
        })
        .map(|agent| {
            json::obj(vec![
                ("agent_id", json::s(&agent.agent_id)),
                ("status", json::s(&agent.status)),
                ("last_heartbeat", json::f(agent.last_heartbeat)),
            ])
        })
        .collect()
}

pub fn lineage(state: &State, agent_id: &str) -> Value {
    let mut ancestors = Vec::new();
    let mut current = agent_id.to_string();
    loop {
        let Some(agent) = state.agent(&current) else {
            break;
        };
        let Some(parent) = agent.parent_id.clone() else {
            break;
        };
        let grand = state.agent(&parent).and_then(|row| row.parent_id.clone());
        ancestors.push(json::obj(vec![
            ("agent_id", json::s(&parent)),
            ("parent_id", json::opt_string(&grand)),
        ]));
        current = parent;
    }
    let mut descendants = Vec::new();
    let mut stack = vec![agent_id.to_string()];
    while let Some(current) = stack.pop() {
        let children: Vec<String> = state
            .agents
            .iter()
            .filter(|agent| {
                agent.parent_id.as_deref() == Some(current.as_str()) && agent.status == "active"
            })
            .map(|agent| agent.agent_id.clone())
            .collect();
        for child in children {
            descendants.push(json::obj(vec![
                ("agent_id", json::s(&child)),
                ("parent_id", json::s(&current)),
            ]));
            stack.push(child);
        }
    }
    json::obj(vec![
        ("ancestors", json::arr(ancestors)),
        ("descendants", json::arr(descendants)),
    ])
}

pub fn worktree_of(project_root: Option<&Path>, explicit: Option<&str>) -> String {
    // Python stores `worktree_root or effective_root`: the caller's text as
    // given, and the resolved project root when it is absent or empty.
    if let Some(path) = explicit.filter(|path| !path.is_empty()) {
        return path.to_string();
    }
    if let Some(root) = project_root {
        return util::path_str(root);
    }
    util::path_str(&std::env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf()))
}
