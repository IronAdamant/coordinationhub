//! Tool dispatch. One method per MCP tool, plus the additive `who` tool.

use crate::act_board;
use crate::act_identity;
use crate::act_lock;
use crate::act_seal;
use crate::act_view::{self, Graph};
use crate::db::{self, Store};
use crate::json::{self, Value};
use crate::util;
use crate::validate::{self, Schema};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub struct Engine {
    pub store: Store,
    pub project_root: Option<PathBuf>,
    pub explicit_storage: bool,
    pub namespace: String,
    pub graph: Option<Graph>,
    pub schema: Schema,
    /// Set by the transport when the client cancels the call this engine is
    /// running; every wait checks it between polls.
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Engine {
    pub fn open(
        storage_dir: Option<&Path>,
        project_root: Option<&Path>,
        namespace: &str,
    ) -> Result<Self, String> {
        Self::open_with_options(storage_dir, project_root, false, namespace)
    }

    pub fn open_with_options(
        storage_dir: Option<&Path>,
        project_root: Option<&Path>,
        allow_home_root: bool,
        namespace: &str,
    ) -> Result<Self, String> {
        if let Some(dir) = storage_dir {
            crate::root_guard::reject_unsafe_file_path(&dir.to_string_lossy())?;
        }
        let detected = crate::root_guard::resolve_project_root(project_root, allow_home_root)?;
        let storage = db::resolve_storage(storage_dir, detected.as_deref());
        let store = Store::open(&storage)?;
        let schema = validate::load_schema();
        let mut engine = Self {
            store,
            project_root: detected,
            explicit_storage: storage_dir.is_some(),
            namespace: namespace.to_string(),
            graph: None,
            schema,
            cancel: None,
        };
        let (loaded, graph) = act_view::load_spec(
            &mut engine.store.state,
            engine.project_root.as_deref(),
            None,
        );
        let _ = loaded;
        engine.graph = graph;
        let _ = engine.store.commit();
        Ok(engine)
    }

    pub fn tool_count(&self) -> i64 {
        (self.schema.tools.len() + 1) as i64
    }

    pub fn call(&mut self, tool: &str, args: &Value) -> Result<Value, String> {
        self.invoke(tool, args, true)
    }

    pub fn call_cli(&mut self, tool: &str, args: &Value) -> Result<Value, String> {
        self.invoke(tool, args, false)
    }

    fn invoke(&mut self, tool: &str, args: &Value, check_schema: bool) -> Result<Value, String> {
        if !matches!(args, Value::Object(_)) && !matches!(args, Value::Null) {
            return Err(format!(
                "{tool}: value must be of type 'object' (got {})",
                args.py_type_name()
            ));
        }
        let raw_args = if matches!(args, Value::Null) {
            Value::Object(vec![])
        } else {
            args.clone()
        };
        validate::check_numbers(&raw_args)
            .map_err(|err| format!("Input validation error: {err}"))?;
        let tool_schema = self
            .schema
            .tools
            .iter()
            .find(|(name, _)| name == tool)
            .map(|(_, spec)| spec);
        let (meta, args) = crate::root_guard::extract_call_meta(tool, tool_schema, &raw_args)?;
        // Per-call `project_root` routing: when the caller names another repo
        // and no explicit `--storage-dir` pins this engine, route cleanly to
        // that repo's store. Otherwise temporarily use the per-call root for
        // path normalisation while preserving the engine's original root.
        if let Some(call_root) = meta.project_root.as_ref() {
            let differs = self.project_root.as_deref() != Some(call_root.as_path());
            if differs && !self.explicit_storage {
                let mut routed = Engine::open_with_options(
                    None,
                    Some(call_root),
                    meta.allow_home_root,
                    &self.namespace,
                )?;
                routed.cancel = self.cancel.clone();
                let res = routed.invoke_inner(tool, &args, check_schema)?;
                return Ok(if check_schema {
                    crate::root_guard::shape_compact(res, meta.verbose, meta.max_bytes)
                } else {
                    res
                });
            }
            let prev = self.project_root.replace(call_root.clone());
            let outcome = self.invoke_inner(tool, &args, check_schema);
            self.project_root = prev;
            let res = outcome?;
            return Ok(if check_schema {
                crate::root_guard::shape_compact(res, meta.verbose, meta.max_bytes)
            } else {
                res
            });
        }
        let res = self.invoke_inner(tool, &args, check_schema)?;
        Ok(if check_schema {
            crate::root_guard::shape_compact(res, meta.verbose, meta.max_bytes)
        } else {
            res
        })
    }

    fn invoke_inner(
        &mut self,
        tool: &str,
        args: &Value,
        check_schema: bool,
    ) -> Result<Value, String> {
        if tool == "who" {
            if let Err(err) = who_arguments(args) {
                return Err(format!("Input validation error: who: {err}"));
            }
        } else if !self.schema.tools.iter().any(|(name, _)| name == tool) {
            return Err(validate::unknown_tool(&self.schema, tool));
        } else if check_schema {
            validate::validate_tool(&self.schema, tool, args)
                .map_err(|err| format!("Input validation error: {err}"))?;
        }
        // Checked for the CLI too, which skips the schema.
        act_lock::check_region_args(tool, args)?;
        if tool == "register_agent" {
            act_identity::check_agent_ids(args)?;
        }
        if tool == "who" {
            self.store.begin()?;
            if let Some(id) = act_identity::caller_of("who", args) {
                act_identity::touch(&mut self.store.state, id);
            }
            let value = self.who(args);
            let saved = self.store.commit();
            self.store.end();
            saved?;
            return Ok(value);
        }
        if tool == "validate_wave" {
            // The check normalises every glob (file-system reads) and
            // compares every pair: never under the store lock. Only the
            // members (or upstream wave state) are read under it.
            let needs_state = opt_str(args, "upstream_wave_id").is_some();
            let (members, roles, empty_why, snap) = match act_lock::wave_members_from_args(args)? {
                Some(members) => {
                    let snap = if needs_state {
                        self.store.begin()?;
                        let cloned = self.store.state.clone();
                        self.store.end();
                        Some(cloned)
                    } else {
                        None
                    };
                    (members, act_lock::wave_roles_from_args(args), None, snap)
                }
                None => {
                    self.store.begin()?;
                    let members = act_lock::wave_members_from_state(&self.store.state);
                    let roles = act_lock::wave_roles_from_state(&self.store.state);
                    let snap = needs_state.then(|| self.store.state.clone());
                    self.store.end();
                    (members, roles, Some(act_lock::NO_ACTIVE_AGENTS), snap)
                }
            };
            if empty_why.is_some() {
                act_lock::check_wave_size(&members)?;
            }
            let base = act_lock::wave_verdict(&members, self.project_root.as_deref(), empty_why);
            return Ok(act_lock::attach_wave_governance(
                base,
                &members,
                &roles,
                snap.as_ref(),
                args,
                self.project_root.as_deref(),
            ));
        }
        if blocks(tool, args) {
            return self.blocking(tool, args);
        }
        self.store.begin()?;
        // Any call that names its agent shows the agent is alive.
        let beat = act_identity::caller_of(tool, args)
            .map(|id| act_identity::touch(&mut self.store.state, id))
            .unwrap_or(false);
        let result = self.dispatch(tool, args);
        match result {
            Ok(value) => {
                let saved = if read_only(tool, args) && !beat {
                    Ok(())
                } else {
                    self.store.commit()
                };
                self.store.end();
                saved.map(|_| value)
            }
            Err(err) => {
                self.store.end();
                Err(err)
            }
        }
    }

    fn url(&self) -> String {
        std::env::var("COORDINATIONHUB_COORDINATION_URL")
            .unwrap_or_else(|_| "http://localhost:9877".into())
    }

    fn dispatch(&mut self, tool: &str, args: &Value) -> Result<Value, String> {
        let root = self.project_root.clone();
        let graph_loaded = self.graph.is_some();
        let graph = self.graph.clone();
        let tools = (self.schema.tools.len() + 1) as i64;
        let url = self.url();
        let state = &mut self.store.state;
        let root_ref = root.as_deref();
        Ok(match tool {
            "register_agent" => {
                let id = need_str(args, "agent_id")?;
                // Re-registering without parent_id keeps the parent the agent
                // already has, so deregistering and registering again cannot
                // turn a depth-2 agent into a root with two more levels. A
                // parent whose row is gone (pruned) cannot be kept.
                let kept = match opt_str(args, "parent_id") {
                    Some(_) => None,
                    None => state
                        .agent(id)
                        .and_then(|agent| agent.parent_id.clone())
                        .filter(|parent| state.agent(parent).is_some()),
                };
                let parent = opt_str(args, "parent_id").or(kept.as_deref());
                act_identity::check_parent_lineage(state, id, parent)?;
                let worktree = act_identity::worktree_of(root_ref, opt_str(args, "worktree_root"));
                let mut value = act_identity::register(
                    state,
                    id,
                    parent,
                    &worktree,
                    None,
                    None,
                    graph_loaded,
                    &url,
                );
                if let Some(graph_id) = opt_str(args, "graph_agent_id") {
                    if let Some(graph) = &self.graph {
                        if let Some(agent) = graph.agents.iter().find(|agent| agent.id == graph_id)
                        {
                            let now = util::now();
                            let encoded = json::dumps(&json::string_list(&agent.responsibilities));
                            state.responsibilities.push(crate::db::Responsibility {
                                agent_id: id.into(),
                                graph_agent_id: Some(graph_id.into()),
                                role: Some(agent.role.clone()),
                                model: Some(agent.model.clone()),
                                responsibilities: Some(encoded.clone()),
                                current_task: None,
                                scope: None,
                                updated_at: now,
                            });
                            if let Value::Object(pairs) = &mut value {
                                pairs.push((
                                    "responsibilities".into(),
                                    json::parse_stored(&encoded)
                                        .unwrap_or_else(|_| json::arr(vec![])),
                                ));
                                pairs.push(("role".into(), json::s(&agent.role)));
                                pairs.push(("graph_agent_id".into(), json::s(graph_id)));
                                pairs.push(("current_task".into(), json::null()));
                            }
                        }
                    }
                }
                value
            }
            "heartbeat" => act_identity::heartbeat(state, need_str(args, "agent_id")?),
            "deregister_agent" => {
                let id = need_str(args, "agent_id")?;
                let mut reply = act_identity::deregister(state, id);
                let outcome = opt_str(args, "outcome")
                    .or_else(|| opt_bool(args, "failed", false).then_some("failed"));
                if let Some(out_str) = outcome {
                    let mut rec_pairs =
                        vec![("agent_id", json::s(id)), ("outcome", json::s(out_str))];
                    for k in ["conversation_id", "wave_id", "scope_fingerprint", "reason"] {
                        if let Some(v) = opt_str(args, k) {
                            rec_pairs.push((k, json::s(v)));
                        }
                    }
                    if let Some(g) = opt_i(args, "generation") {
                        rec_pairs.push(("generation", json::i(g)));
                    }
                    if let Some(sr) = opt_i(args, "surgical_round") {
                        rec_pairs.push(("surgical_round", json::i(sr)));
                    }
                    let rec = crate::ratchet::record_outcome(state, &json::obj(rec_pairs))?;
                    if let Value::Object(pairs) = &mut reply {
                        if let Some(resumable) = rec.get("resumable").cloned() {
                            pairs.push(("resumable".into(), resumable));
                        }
                        pairs.push(("outcome".into(), json::s(out_str)));
                    }
                }
                reply
            }
            "list_agents" => {
                let active_only = opt_bool(args, "active_only", true);
                let stale = opt_f(args, "stale_timeout", 600.0);
                let mut value = act_identity::list_rows(state, active_only, stale, false);
                if active_only {
                    with_quiet(&mut value, act_identity::quiet_agents(state, stale), stale);
                    let rows = act_identity::quiet_rows(state, stale);
                    if !rows.is_empty() {
                        if let Value::Object(pairs) = &mut value {
                            pairs.insert(0, ("quiet".into(), json::arr(rows)));
                        }
                    }
                }
                value
            }
            "get_agent_relations" => act_identity::relations(
                state,
                need_str(args, "agent_id")?,
                opt_str(args, "mode").unwrap_or("lineage"),
            ),
            "acquire_lock" => acquire_from_args(state, args, root_ref, 1)?,
            "release_lock" => match args.get("document_path") {
                Some(Value::Array(items)) => {
                    let region = (opt_i(args, "region_start"), opt_i(args, "region_end"));
                    let paths = act_lock::path_list("release_lock", items, region, root_ref)?;
                    act_lock::release_many(
                        state,
                        &paths,
                        need_str(args, "agent_id")?,
                        region,
                        root_ref,
                    )
                }
                _ => act_lock::release(
                    state,
                    need_str(args, "document_path")?,
                    need_str(args, "agent_id")?,
                    opt_i(args, "region_start"),
                    opt_i(args, "region_end"),
                    root_ref,
                ),
            },
            "refresh_lock" => act_lock::refresh(
                state,
                need_str(args, "document_path")?,
                need_str(args, "agent_id")?,
                opt_f(args, "ttl", act_lock::default_ttl()),
                opt_i(args, "region_start"),
                opt_i(args, "region_end"),
                root_ref,
            ),
            "get_lock_status" => {
                act_lock::status(state, need_str(args, "document_path")?, root_ref)
            }
            "list_locks" => act_lock::list_locks(state, opt_str(args, "agent_id")),
            "admin_locks" => self.admin_locks(args)?,
            "broadcast" => act_board::broadcast(
                state,
                need_str(args, "agent_id")?,
                opt_str(args, "document_path"),
                opt_f(args, "ttl", 30.0),
                opt_strings(args, "handoff_targets").as_deref(),
                opt_bool(args, "require_ack", false),
                opt_str(args, "message"),
                root_ref,
            ),
            "acknowledge_broadcast" => act_board::ack_broadcast(
                state,
                need_i(args, "broadcast_id")?,
                need_str(args, "agent_id")?,
            ),
            "wait_for_broadcast_acks" => {
                let status = act_board::broadcast_status(state, need_i(args, "broadcast_id")?);
                if status.get("found").and_then(Value::as_bool) != Some(true) {
                    json::obj(vec![
                        ("timed_out", json::b(true)),
                        ("reason", json::s("not_found")),
                    ])
                } else {
                    let expected = status
                        .get("expected_count")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    let acked = status
                        .get("acknowledged_by")
                        .cloned()
                        .unwrap_or(json::arr(vec![]));
                    let pending = status
                        .get("pending_acks")
                        .cloned()
                        .unwrap_or(json::arr(vec![]));
                    let acked_len = acked
                        .as_array()
                        .map(|items| items.len() as i64)
                        .unwrap_or(0);
                    if expected <= 0 {
                        json::obj(vec![
                            ("timed_out", json::b(false)),
                            ("acknowledged_by", acked),
                        ])
                    } else {
                        json::obj(vec![
                            ("timed_out", json::b(acked_len < expected)),
                            ("acknowledged_by", acked),
                            ("pending_acks", pending),
                        ])
                    }
                }
            }
            "wait_for_locks" => {
                let paths = opt_strings(args, "document_paths").unwrap_or_default();
                let busy = paths.iter().any(|path| {
                    act_lock::status(state, path, root_ref)
                        .get("locked")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                });
                json::obj(vec![
                    ("ready", json::b(!busy)),
                    ("timed_out", json::b(busy)),
                    ("document_paths", json::string_list(&paths)),
                ])
            }
            "await_agent" => json::obj(vec![
                ("awaited", json::b(false)),
                ("agent_id", json::s(need_str(args, "agent_id")?)),
                ("status", json::s("timeout")),
                ("timeout_s", json::f(opt_f(args, "timeout_s", 60.0))),
            ]),
            "notify_change" => act_lock::notify(
                state,
                need_str(args, "document_path")?,
                need_str(args, "change_type")?,
                need_str(args, "agent_id")?,
                root_ref,
            ),
            "get_notifications" => {
                if opt_f_opt(args, "prune_max_age_seconds").is_some()
                    || opt_i(args, "prune_max_entries").is_some()
                {
                    let _ = act_lock::prune_notifications(
                        state,
                        opt_f_opt(args, "prune_max_age_seconds"),
                        opt_i(args, "prune_max_entries"),
                    );
                }
                let mut value = act_lock::notifications(
                    state,
                    opt_f_opt(args, "since"),
                    opt_str(args, "exclude_agent"),
                    opt_i(args, "limit").unwrap_or(100),
                );
                with_lock_warnings(&mut value, state, args);
                value
            }
            "get_conflicts" => act_lock::conflicts(
                state,
                opt_str(args, "document_path"),
                opt_str(args, "agent_id"),
                opt_i(args, "limit").unwrap_or(20),
                root_ref,
            ),
            "get_contention_hotspots" => {
                act_lock::hotspots(state, opt_i(args, "limit").unwrap_or(10))
            }
            "status" => act_board::system_status(state, graph_loaded, tools),
            "load_coordination_spec" => {
                let path = opt_str(args, "path");
                let (value, graph) = act_view::load_spec(state, root_ref, path);
                let loaded = value
                    .get("loaded")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let missing = path
                    .map(|path| !std::path::Path::new(path).is_file())
                    .unwrap_or(false);
                if !missing {
                    state.record_event(
                        "graph.loaded",
                        json::obj(vec![
                            ("loaded", json::b(loaded)),
                            (
                                "path",
                                match path {
                                    Some(path) => json::s(path),
                                    None => json::null(),
                                },
                            ),
                        ]),
                    );
                }
                self.graph = graph;
                value
            }
            "scan_project" => {
                let exts = opt_strings(args, "extensions");
                if let Some(exts) = &exts {
                    if exts.is_empty() {
                        return Ok(json::obj(vec![
                            ("scanned", json::i(0)),
                            ("owned", json::i(0)),
                            ("error", json::s("extensions list cannot be empty")),
                        ]));
                    }
                }
                act_view::scan(
                    state,
                    root_ref,
                    opt_str(args, "worktree_root"),
                    exts.as_deref(),
                )
            }
            "get_agent_status" => act_view::agent_status(state, need_str(args, "agent_id")?),
            "get_file_agent_map" => act_view::file_map(state, opt_str(args, "agent_id")),
            "update_agent_status" => act_board::update_agent_status(
                state,
                need_str(args, "agent_id")?,
                opt_str(args, "current_task").map(|s| s.to_string()),
                opt_strings(args, "scope"),
            ),
            "get_agent_tree" => act_view::agent_tree(state, opt_str(args, "agent_id")),
            "run_assessment" => {
                let implicit;
                let graph_ref = if let Some(graph) = graph.as_ref() {
                    graph
                } else {
                    implicit = act_view::implicit_graph(state);
                    &implicit
                };
                let value = act_view::assess(
                    state,
                    root_ref,
                    opt_str(args, "suite_path"),
                    opt_str(args, "format").unwrap_or("markdown"),
                    opt_str(args, "graph_agent_id"),
                    Some(graph_ref),
                );
                state.record_event(
                    "assessment.completed",
                    json::obj(vec![
                        ("suite_path", json::opt_str(opt_str(args, "suite_path"))),
                        (
                            "graph_agent_id",
                            json::opt_str(opt_str(args, "graph_agent_id")),
                        ),
                        (
                            "scores",
                            value
                                .get("scores")
                                .cloned()
                                .unwrap_or(Value::Object(vec![])),
                        ),
                    ]),
                );
                value
            }
            "send_message" => act_board::send_message(
                state,
                need_str(args, "from_agent_id")?,
                need_str(args, "to_agent_id")?,
                need_str(args, "message_type")?,
                args.get("payload"),
                opt_str(args, "caller_agent_id"),
                true,
            ),
            "manage_messages" => self.manage_messages(args)?,
            "create_task" => {
                let task_id = need_str(args, "task_id")?;
                let parent = need_str(args, "parent_agent_id")?;
                let description = need_str(args, "description")?;
                let value = act_board::create_task(
                    state,
                    task_id,
                    parent,
                    description,
                    opt_strings(args, "depends_on").as_deref(),
                    opt_i(args, "priority").unwrap_or(0),
                )?;
                state.record_event(
                    "task.created",
                    json::obj(vec![
                        ("task_id", json::s(task_id)),
                        ("parent_agent_id", json::s(parent)),
                        ("description", json::s(description)),
                    ]),
                );
                value
            }
            "assign_task" => act_board::assign_task(
                state,
                need_str(args, "task_id")?,
                need_str(args, "assigned_agent_id")?,
                opt_bool(args, "force", false),
            ),
            "update_task_status" => act_board::update_task(
                state,
                need_str(args, "task_id")?,
                need_str(args, "status")?,
                opt_str(args, "summary").map(|s| s.to_string()),
                opt_str(args, "blocked_by").map(|s| s.to_string()),
                opt_str(args, "error").map(|s| s.to_string()),
            ),
            "query_tasks" => act_board::query_tasks(
                state,
                need_str(args, "query_type")?,
                opt_str(args, "task_id"),
                opt_str(args, "parent_agent_id"),
                opt_str(args, "assigned_agent_id"),
                opt_str(args, "parent_task_id"),
                opt_str(args, "root_task_id"),
            ),
            "create_subtask" => act_board::create_subtask(
                state,
                need_str(args, "task_id")?,
                need_str(args, "parent_task_id")?,
                need_str(args, "parent_agent_id")?,
                need_str(args, "description")?,
                opt_strings(args, "depends_on").as_deref(),
                opt_i(args, "priority").unwrap_or(0),
            )?,
            "wait_for_task" => json::obj(vec![
                ("task_id", json::s(need_str(args, "task_id")?)),
                ("status", json::s("timeout")),
                ("timed_out", json::b(true)),
                ("timeout_s", json::f(opt_f(args, "timeout_s", 60.0))),
            ]),
            "get_available_tasks" => act_board::available_tasks(
                state,
                opt_str(args, "agent_id"),
                opt_bool(args, "unassigned_only", false),
            ),
            "task_failures" => act_board::task_failures(
                state,
                need_str(args, "action")?,
                opt_str(args, "task_id"),
                opt_i(args, "limit").unwrap_or(50),
            ),
            "manage_work_intents" => self.manage_intents(args)?,
            "hand_back" => act_board::hand_back(
                state,
                need_str(args, "agent_id")?,
                need_str(args, "summary")?,
                &opt_strings(args, "files").unwrap_or_default(),
                opt_str(args, "to"),
            )?,
            "get_hand_backs" => act_board::hand_backs(
                state,
                opt_bool(args, "include_acknowledged", false),
                opt_str(args, "from_agent_id"),
                opt_i(args, "limit").unwrap_or(20),
            ),
            "wait_for_handoff" => self.wait_handoff(args)?,
            "acknowledge_handoff" => {
                let id = need_i(args, "handoff_id")?;
                let agent = need_str(args, "agent_id")?;
                let reply = act_board::ack_handoff(state, id, agent);
                act_board::explain_handoff(state, id, Some(agent), reply)
            }
            "complete_handoff" | "cancel_handoff" => {
                let id = need_i(args, "handoff_id")?;
                let reply = act_board::finish_handoff(state, id, tool == "complete_handoff");
                act_board::explain_handoff(state, id, None, reply)
            }
            "manage_dependencies" => act_board::manage_deps(
                state,
                need_str(args, "mode")?,
                opt_str(args, "agent_id"),
                opt_str(args, "dependent_agent_id"),
                opt_str(args, "depends_on_agent_id"),
                opt_str(args, "depends_on_task_id"),
                opt_str(args, "condition").unwrap_or("task_completed"),
                opt_i(args, "dep_id"),
            ),
            "acquire_coordinator_lease" => act_board::acquire_lease(
                state,
                need_str(args, "agent_id")?,
                opt_value(args, "ttl"),
                true,
            ),
            "manage_leases" => self.manage_leases(args)?,
            "spawn_subagent" => act_board::spawn(
                state,
                need_str(args, "parent_agent_id")?,
                opt_str(args, "subagent_type"),
                opt_str(args, "description"),
                opt_str(args, "prompt"),
                opt_str(args, "source").unwrap_or("external"),
            ),
            "report_subagent_spawned" => act_board::report_spawned(
                state,
                need_str(args, "parent_agent_id")?,
                opt_str(args, "subagent_type"),
                need_str(args, "child_agent_id")?,
                opt_str(args, "source").unwrap_or("external"),
                opt_str(args, "caller_agent_id"),
            ),
            "get_pending_spawns" => act_board::pending_spawns(
                state,
                need_str(args, "parent_agent_id")?,
                opt_bool(args, "include_consumed", false),
            ),
            "await_subagent_registration" => json::obj(vec![
                ("registered", json::b(false)),
                ("timed_out", json::b(true)),
                (
                    "parent_agent_id",
                    json::s(need_str(args, "parent_agent_id")?),
                ),
            ]),
            "request_subagent_deregistration" => act_board::request_stop(
                state,
                need_str(args, "parent_agent_id")?,
                need_str(args, "child_agent_id")?,
            ),
            "is_subagent_stop_requested" => {
                act_board::stop_requested(state, need_str(args, "agent_id")?)
            }
            "await_subagent_stopped" => {
                let child = need_str(args, "child_agent_id")?;
                let stopped = state
                    .agent(child)
                    .map(|agent| agent.status == "stopped")
                    .unwrap_or(true);
                if stopped {
                    json::obj(vec![
                        ("stopped", json::b(true)),
                        ("child_agent_id", json::s(child)),
                    ])
                } else {
                    json::obj(vec![
                        ("stopped", json::b(false)),
                        ("timed_out", json::b(true)),
                        ("escalate", json::b(true)),
                        ("child_agent_id", json::s(child)),
                    ])
                }
            }
            "seal_put" => act_seal::seal_put(state, args, root_ref)?,
            "seal_check" => act_seal::seal_check(state, args, root_ref)?,
            "seal_ls" => act_seal::seal_ls(state, args)?,
            "plan_set" => act_seal::plan_set(state, args)?,
            "plan_supersede" => act_seal::plan_supersede(state, args)?,
            "plan_get" => act_seal::plan_get(state),
            "validate_wave" => act_lock::validate_wave(state, args, root_ref)?,
            "seam_defect" => act_seal::seam_defect(state, args, root_ref)?,
            "session_outcome" => crate::ratchet::handle_tool(state, args)?,
            "check_scope_expansion" => {
                crate::seam_waves::check_scope_expansion(state, args, root_ref)?
            }
            "wave_barrier" => crate::wave_barrier::handle_barrier_tool(state, args, root_ref)?,
            other => return Err(validate::unknown_tool(&self.schema, other)),
        })
    }

    fn admin_locks(&mut self, args: &Value) -> Result<Value, String> {
        let action = need_str(args, "action")?;
        let state = &mut self.store.state;
        Ok(match action {
            "release_by_agent" => {
                let Some(agent) = opt_str(args, "agent_id") else {
                    return Ok(json::obj(vec![(
                        "error",
                        json::s("agent_id is required for release_by_agent"),
                    )]));
                };
                let value = act_lock::release_agent(state, agent);
                let removed = value.get("released").and_then(Value::as_i64).unwrap_or(0);
                if removed > 0 {
                    state.record_event(
                        "lock.released",
                        json::obj(vec![
                            ("agent_id", json::s(agent)),
                            ("bulk", json::b(true)),
                            ("count", json::i(removed)),
                        ]),
                    );
                }
                value
            }
            "reap_expired" => act_lock::reap_expired(state, opt_f(args, "grace_seconds", 0.0)),
            "reap_stale" => {
                let mut result = act_identity::reap_stale(state, opt_f(args, "timeout", 600.0));
                let stopped: Vec<String> = state
                    .agents
                    .iter()
                    .filter(|agent| agent.status == "stopped")
                    .map(|agent| agent.agent_id.clone())
                    .collect();
                let (live, expired) = act_lock::take_locks(state, util::now(), |lock| {
                    stopped.iter().any(|id| id == &lock.locked_by)
                });
                if let Value::Object(pairs) = &mut result {
                    pairs.push((
                        "locks_released".into(),
                        json::i((live.len() + expired.len()) as i64),
                    ));
                }
                result
            }
            other => json::obj(vec![("error", json::s(format!("Unknown action: {other}")))]),
        })
    }

    fn manage_messages(&mut self, args: &Value) -> Result<Value, String> {
        let action = need_str(args, "action")?;
        let state = &mut self.store.state;
        Ok(match action {
            "send" => {
                let (Some(from), Some(to), Some(kind)) = (
                    opt_str(args, "from_agent_id"),
                    opt_str(args, "to_agent_id"),
                    opt_str(args, "message_type"),
                ) else {
                    return Ok(json::obj(vec![(
                        "error",
                        json::s(
                            "from_agent_id, to_agent_id, and message_type are required for send",
                        ),
                    )]));
                };
                act_board::send_message(
                    state,
                    from,
                    to,
                    kind,
                    args.get("payload"),
                    opt_str(args, "caller_agent_id"),
                    true,
                )
            }
            "get" => act_board::get_messages(
                state,
                need_str(args, "agent_id")?,
                opt_bool(args, "unread_only", false),
                opt_i(args, "limit").unwrap_or(50),
                opt_i(args, "since_id"),
                opt_str(args, "caller_agent_id"),
            ),
            "mark_read" => {
                let ids = args
                    .get("message_ids")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().filter_map(Value::as_i64).collect::<Vec<_>>());
                act_board::mark_read(
                    state,
                    need_str(args, "agent_id")?,
                    ids.as_deref(),
                    opt_str(args, "caller_agent_id"),
                )
            }
            other => json::obj(vec![(
                "error",
                json::s(format!(
                    "Unknown action: {}",
                    json::py_repr(&json::s(other))
                )),
            )]),
        })
    }

    fn manage_intents(&mut self, args: &Value) -> Result<Value, String> {
        let action = need_str(args, "action")?;
        let state = &mut self.store.state;
        let root = self.project_root.clone();
        Ok(match action {
            "declare" => {
                let (Some(agent), Some(path), Some(intent)) = (
                    opt_str(args, "agent_id"),
                    opt_str(args, "document_path"),
                    opt_str(args, "intent"),
                ) else {
                    return Ok(json::obj(vec![(
                        "error",
                        json::s("document_path and intent are required for declare"),
                    )]));
                };
                act_board::declare_intent(
                    state,
                    agent,
                    path,
                    intent,
                    opt_f(args, "ttl", 60.0),
                    root.as_deref(),
                )
            }
            "get" => act_board::list_intents(state, opt_str(args, "agent_id")),
            "clear" => act_board::clear_intent(
                state,
                need_str(args, "agent_id")?,
                opt_str(args, "document_path"),
                root.as_deref(),
            ),
            other => json::obj(vec![(
                "error",
                json::s(format!(
                    "Unknown action: {}",
                    json::py_repr(&json::s(other))
                )),
            )]),
        })
    }

    fn manage_leases(&mut self, args: &Value) -> Result<Value, String> {
        let action = need_str(args, "action")?;
        if action != "get" && action != "leader" && opt_str(args, "agent_id").is_none() {
            return Err(format!(
                "agent_id is required for action '{action}'; pass the agent acting on the lease"
            ));
        }
        let state = &mut self.store.state;
        Ok(match action {
            "acquire" => act_board::acquire_lease(
                state,
                need_str(args, "agent_id")?,
                opt_value(args, "ttl"),
                true,
            ),
            "refresh" => act_board::refresh_lease(state, need_str(args, "agent_id")?),
            "release" => act_board::release_lease_tool(state, need_str(args, "agent_id")?),
            "leader" | "get" => act_board::leader(state),
            "claim" => act_board::claim_leadership(
                state,
                need_str(args, "agent_id")?,
                opt_value(args, "ttl"),
            ),
            other => json::obj(vec![(
                "error",
                json::s(format!(
                    "Unknown action: {}",
                    json::py_repr(&json::s(other))
                )),
            )]),
        })
    }

    fn wait_handoff(&mut self, args: &Value) -> Result<Value, String> {
        let id = need_i(args, "handoff_id")?;
        let mode = opt_str(args, "mode").unwrap_or("completion");
        let state = &mut self.store.state;
        Ok(match mode {
            "ack" => act_board::ack_handoff(state, id, need_str(args, "agent_id")?),
            "complete" => act_board::finish_handoff(state, id, true),
            "cancel" => act_board::finish_handoff(state, id, false),
            "status" => match state.handoffs.iter().find(|row| row.id == id) {
                Some(row) => act_board::handoff_record(row),
                None => json::obj(vec![("error", json::s(format!("Handoff {id} not found")))]),
            },
            "completion" => {
                let done = state
                    .handoffs
                    .iter()
                    .find(|row| row.id == id)
                    .map(|row| row.status == "completed")
                    .unwrap_or(false);
                json::obj(vec![
                    ("timed_out", json::b(!done)),
                    ("handoff_id", json::i(id)),
                ])
            }
            other => json::obj(vec![(
                "error",
                json::s(format!("Unknown mode: {}", json::py_repr(&json::s(other)))),
            )]),
        })
    }

    fn who(&mut self, args: &Value) -> Value {
        let action = opt_str(args, "action").unwrap_or("status");
        let ttl = opt_f(args, "ttl", 600.0);
        let root = self.project_root.clone();
        let area = opt_str(args, "area").map(|area| act_view::norm_area(area, root.as_deref()));
        act_view::who(
            &mut self.store.state,
            action,
            opt_str(args, "agent_id"),
            area.as_deref(),
            opt_str(args, "to_agent_id"),
            ttl,
            opt_str(args, "note"),
        )
    }

    pub fn dashboard(&mut self) -> Value {
        let _ = self.store.begin();
        let value = act_view::dashboard(&self.store.state);
        self.store.end();
        value
    }

    pub fn cursor(&mut self) -> u64 {
        let _ = self.store.begin();
        let cursor = self.store.event_cursor();
        self.store.end();
        cursor
    }

    fn view<T>(&mut self, body: impl FnOnce(&mut Self) -> T) -> Result<T, String> {
        self.store.begin()?;
        let value = body(self);
        self.store.end();
        Ok(value)
    }

    fn edit<T>(&mut self, body: impl FnOnce(&mut Self) -> T) -> Result<T, String> {
        self.store.begin()?;
        let value = body(self);
        let saved = self.store.commit();
        self.store.end();
        saved.map(|_| value)
    }

    /// Runs a call that waits. Its timeout is capped at `max_wait_s()` (600 s
    /// unless `COORDINATIONHUB_MAX_WAIT_S` is lower), well under an MCP
    /// client's idle timeout; a capped reply carries `wait_capped_s`.
    fn blocking(&mut self, tool: &str, args: &Value) -> Result<Value, String> {
        let cap = max_wait_s();
        let (key, scale, default) = wait_timeout(tool);
        let asked = opt_f_opt(args, key).unwrap_or(default) / scale;
        let mut capped_args = args.clone();
        let capped = asked > cap;
        if capped {
            if let Value::Object(pairs) = &mut capped_args {
                pairs.retain(|(name, _)| name != key);
                pairs.push((key.to_string(), json::f(cap * scale)));
            }
        }
        let mut value = self.wait_for(tool, &capped_args)?;
        if capped {
            if let Value::Object(pairs) = &mut value {
                pairs.push(("wait_capped_s".into(), json::f(cap)));
            }
        }
        Ok(value)
    }

    fn cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .map(|flag| flag.load(Ordering::SeqCst))
            .unwrap_or(false)
    }

    /// Sleeps one poll interval, never past `timeout` from `start`, and
    /// says whether waiting may go on: false once the time is up or the
    /// call was cancelled. It wakes every 100 ms to notice a cancel.
    fn pause(&self, start: std::time::Instant, timeout: f64, poll: f64) -> bool {
        let limit = std::time::Duration::from_secs_f64(timeout.max(0.0));
        let elapsed = start.elapsed();
        if self.cancelled() || elapsed >= limit {
            return false;
        }
        let slice = std::time::Duration::from_secs_f64(poll.max(0.0)).min(limit - elapsed);
        let until = std::time::Instant::now() + slice;
        loop {
            let now = std::time::Instant::now();
            if now >= until || self.cancelled() {
                break;
            }
            std::thread::sleep((until - now).min(std::time::Duration::from_millis(100)));
        }
        !self.cancelled() && start.elapsed() < limit
    }

    fn wait_for(&mut self, tool: &str, args: &Value) -> Result<Value, String> {
        match tool {
            "acquire_lock" => self.acquire_retry(args),
            "get_notifications" => self.wait_notifications(args),
            "wait_for_task" => self.wait_task(args),
            "wait_for_locks" => self.wait_locks(args),
            "await_agent" => self.wait_agent(args),
            "await_subagent_registration" => self.wait_registration(args),
            "await_subagent_stopped" => self.wait_stopped(args),
            "wait_for_broadcast_acks" => self.wait_broadcast(args),
            "wait_for_handoff" => self.wait_handoff_done(args),
            _ => Err(format!("unsupported wait {tool}")),
        }
    }

    fn acquire_retry(&mut self, args: &Value) -> Result<Value, String> {
        let max_retries = opt_i(args, "max_retries").unwrap_or(5);
        let mut backoff = opt_f(args, "backoff_ms", 100.0);
        let timeout_ms = opt_f(args, "timeout_ms", 5000.0);
        let started = std::time::Instant::now();
        let mut attempt = 0_i64;
        loop {
            let current = attempt + 1;
            let result = self.edit(|engine| {
                let root = engine.project_root.clone();
                acquire_from_args(&mut engine.store.state, args, root.as_deref(), current)
            })??;
            // A superseded area stays refused however long one waits.
            if result.get("acquired").and_then(Value::as_bool) == Some(true)
                || result.get("superseded").is_some()
            {
                return Ok(result);
            }
            if attempt < max_retries {
                let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
                let unit = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| (d.subsec_nanos() % 1000) as f64 / 999.0)
                    .unwrap_or(0.5);
                let jitter = backoff * (0.5 + unit);
                if elapsed_ms + jitter <= timeout_ms {
                    let pause = jitter / 1000.0;
                    if !self.pause(std::time::Instant::now(), pause, pause) && self.cancelled() {
                        return Ok(result);
                    }
                    backoff *= 2.0;
                    attempt += 1;
                    continue;
                }
            }
            return Ok(result);
        }
    }

    fn wait_notifications(&mut self, args: &Value) -> Result<Value, String> {
        if args.get("prune_max_age_seconds").is_some() || args.get("prune_max_entries").is_some() {
            self.edit(|engine| {
                act_lock::prune_notifications(
                    &mut engine.store.state,
                    opt_f_opt(args, "prune_max_age_seconds"),
                    opt_i(args, "prune_max_entries"),
                )
            })?;
        }
        let exclude = opt_str(args, "exclude_agent").map(|s| s.to_string());
        let limit = opt_i(args, "limit").unwrap_or(100);
        let timeout = opt_f(args, "timeout_s", 0.0);
        let poll = opt_f(args, "poll_interval_s", 0.05).max(0.01);
        // Python's hybrid wait spends 0.05 s on its in-process event bus and
        // then gives up before reading the journal when the timeout has
        // already passed. A timeout at or below that window, including a
        // negative one, therefore always times out. This answers at once.
        if timeout <= HYBRID_BUS_WAIT_S {
            return Ok(json::obj(vec![
                ("notifications", json::arr(vec![])),
                ("timed_out", json::b(true)),
            ]));
        }
        let started = std::time::Instant::now();
        let opened = util::now();
        loop {
            let rows = self.view(|engine| {
                notification_window(&engine.store.state, opened, exclude.as_deref(), limit)
            })?;
            if !rows.is_empty() || !self.pause(started, timeout, poll) {
                let timed_out = rows.is_empty();
                let mut value = json::obj(vec![
                    ("notifications", json::arr(rows)),
                    ("timed_out", json::b(timed_out)),
                ]);
                self.view(|engine| with_lock_warnings(&mut value, &engine.store.state, args))?;
                return Ok(value);
            }
        }
    }

    fn wait_task(&mut self, args: &Value) -> Result<Value, String> {
        let task_id = need_str(args, "task_id")?.to_string();
        let timeout = opt_f(args, "timeout_s", 60.0);
        let poll = opt_f(args, "poll_interval_s", 0.05).max(0.01);
        let started = std::time::Instant::now();
        loop {
            let status = self.view(|engine| {
                engine
                    .store
                    .state
                    .tasks
                    .iter()
                    .find(|task| task.id == task_id)
                    .map(|task| task.status.clone())
            })?;
            if matches!(status.as_deref(), Some("completed") | Some("failed")) {
                return Ok(json::obj(vec![
                    ("task_id", json::s(&task_id)),
                    ("status", json::s(status.unwrap_or_default())),
                    ("timed_out", json::b(false)),
                    ("waited_s", json::f(waited(started))),
                ]));
            }
            if !self.pause(started, timeout, poll) {
                return Ok(json::obj(vec![
                    ("task_id", json::s(task_id)),
                    ("status", json::s("timeout")),
                    ("timed_out", json::b(true)),
                    ("timeout_s", json::f(timeout)),
                ]));
            }
        }
    }

    fn wait_locks(&mut self, args: &Value) -> Result<Value, String> {
        let agent = need_str(args, "agent_id")?.to_string();
        let paths = opt_strings(args, "document_paths").unwrap_or_default();
        let timeout = opt_f(args, "timeout_s", 30.0);
        let started = std::time::Instant::now();
        loop {
            let split = self.view(|engine| {
                let root = engine.project_root.clone();
                let mut released = Vec::new();
                let mut waiting = Vec::new();
                for path in &paths {
                    let norm = crate::util::normalize_path(path, root.as_deref());
                    let status = act_lock::status(&engine.store.state, &norm, root.as_deref());
                    let locked = status.get("locked").and_then(Value::as_bool) == Some(true);
                    let holder = status.get("locked_by").and_then(Value::as_str);
                    if !locked || holder == Some(agent.as_str()) {
                        released.push(norm);
                    } else {
                        waiting.push(norm);
                    }
                }
                released.sort();
                waiting.sort();
                released.dedup();
                waiting.dedup();
                (
                    released.into_iter().map(json::s).collect::<Vec<_>>(),
                    waiting.into_iter().map(json::s).collect::<Vec<_>>(),
                )
            })?;
            if split.1.is_empty() || !self.pause(started, timeout, 0.05) {
                return Ok(json::obj(vec![
                    ("released", json::arr(split.0)),
                    ("timed_out", json::arr(split.1)),
                ]));
            }
        }
    }

    fn wait_agent(&mut self, args: &Value) -> Result<Value, String> {
        let agent_id = need_str(args, "agent_id")?.to_string();
        let timeout = opt_f(args, "timeout_s", 60.0);
        let started = std::time::Instant::now();
        loop {
            let status = self.view(|engine| match engine.store.state.agent(&agent_id) {
                None => Some("not_found".to_string()),
                Some(agent) if agent.status == "stopped" => Some("stopped".to_string()),
                Some(_) => None,
            })?;
            if let Some(status) = status {
                return Ok(json::obj(vec![
                    ("awaited", json::b(true)),
                    ("agent_id", json::s(&agent_id)),
                    ("status", json::s(status)),
                    ("waited_s", json::f(waited(started))),
                ]));
            }
            if !self.pause(started, timeout, 0.05) {
                return Ok(json::obj(vec![
                    ("awaited", json::b(false)),
                    ("agent_id", json::s(agent_id)),
                    ("status", json::s("timeout")),
                    ("timeout_s", json::f(timeout)),
                ]));
            }
        }
    }

    fn wait_registration(&mut self, args: &Value) -> Result<Value, String> {
        let parent = need_str(args, "parent_agent_id")?.to_string();
        let kind = opt_str(args, "subagent_type").map(|s| s.to_string());
        let timeout = opt_f_opt(args, "timeout").unwrap_or(300.0);
        let started = std::time::Instant::now();
        loop {
            let found = self.view(|engine| {
                engine
                    .store
                    .state
                    .spawns
                    .iter()
                    .find(|row| {
                        row.parent_agent_id == parent
                            && row.status == "registered"
                            && kind
                                .as_ref()
                                .map(|k| row.subagent_type.as_deref() == Some(k))
                                .unwrap_or(true)
                    })
                    .map(|row| {
                        json::obj(vec![
                            ("task_id", json::s(&row.id)),
                            ("scope_id", json::s(&row.parent_agent_id)),
                            ("subagent_type", json::opt_string(&row.subagent_type)),
                            ("description", json::opt_string(&row.description)),
                            ("prompt", json::opt_string(&row.prompt)),
                            ("created_at", json::f(row.created_at)),
                            (
                                "consumed_at",
                                match row.consumed_at {
                                    Some(n) => json::f(n),
                                    None => json::null(),
                                },
                            ),
                            ("status", json::s(&row.status)),
                            ("source", json::s(&row.source)),
                        ])
                    })
            })?;
            if let Some(spawn) = found {
                return Ok(json::obj(vec![
                    ("registered", json::b(true)),
                    ("spawn", spawn),
                ]));
            }
            if !self.pause(started, timeout, 0.05) {
                return Ok(json::obj(vec![
                    ("timed_out", json::b(true)),
                    ("timeout", json::f(timeout)),
                    ("parent_agent_id", json::s(parent)),
                    ("subagent_type", json::opt_string(&kind)),
                ]));
            }
        }
    }

    fn wait_stopped(&mut self, args: &Value) -> Result<Value, String> {
        let child = need_str(args, "child_agent_id")?.to_string();
        let timeout = opt_f_opt(args, "timeout").unwrap_or(30.0);
        let started = std::time::Instant::now();
        loop {
            let stopped = self.view(|engine| {
                engine
                    .store
                    .state
                    .agent(&child)
                    .map(|agent| agent.status == "stopped")
                    .unwrap_or(true)
            })?;
            if stopped {
                return Ok(json::obj(vec![
                    ("stopped", json::b(true)),
                    ("child_agent_id", json::s(&child)),
                ]));
            }
            if !self.pause(started, timeout, 0.05) {
                return Ok(json::obj(vec![
                    ("timed_out", json::b(true)),
                    ("child_agent_id", json::s(child)),
                    ("timeout", json::f(timeout)),
                    ("escalate", json::b(true)),
                ]));
            }
        }
    }

    fn wait_broadcast(&mut self, args: &Value) -> Result<Value, String> {
        let id = need_i(args, "broadcast_id")?;
        let timeout = opt_f(args, "timeout_s", 30.0);
        let started = std::time::Instant::now();
        loop {
            let status =
                self.view(|engine| act_board::broadcast_status(&engine.store.state, id))?;
            if status.get("found").and_then(Value::as_bool) != Some(true) {
                return Ok(json::obj(vec![
                    ("timed_out", json::b(true)),
                    ("reason", json::s("not_found")),
                ]));
            }
            let expires = status
                .get("expires_at")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let acked = status
                .get("acknowledged_by")
                .cloned()
                .unwrap_or(json::arr(vec![]));
            if expires < util::now() {
                return Ok(json::obj(vec![
                    ("timed_out", json::b(true)),
                    ("reason", json::s("expired")),
                    ("acknowledged_by", acked),
                ]));
            }
            let expected = status
                .get("expected_count")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if expected <= 0 {
                return Ok(json::obj(vec![
                    ("timed_out", json::b(false)),
                    ("acknowledged_by", acked),
                ]));
            }
            let count = acked
                .as_array()
                .map(|items| items.len() as i64)
                .unwrap_or(0);
            if count >= expected || !self.pause(started, timeout, 0.05) {
                let pending = status
                    .get("pending_acks")
                    .cloned()
                    .unwrap_or(json::arr(vec![]));
                return Ok(json::obj(vec![
                    ("timed_out", json::b(count < expected)),
                    ("acknowledged_by", acked),
                    ("pending_acks", pending),
                ]));
            }
        }
    }

    fn wait_handoff_done(&mut self, args: &Value) -> Result<Value, String> {
        let id = need_i(args, "handoff_id")?;
        let timeout = opt_f(args, "timeout_s", 30.0);
        let started = std::time::Instant::now();
        loop {
            let done = self.view(|engine| {
                engine
                    .store
                    .state
                    .handoffs
                    .iter()
                    .find(|row| row.id == id)
                    .map(|row| row.status == "completed")
                    .unwrap_or(false)
            })?;
            if done || !self.pause(started, timeout, 0.05) {
                return Ok(json::obj(vec![
                    ("timed_out", json::b(!done)),
                    ("handoff_id", json::i(id)),
                ]));
            }
        }
    }
}

/// The tools that change nothing in the store whatever their arguments, and
/// carry `readOnlyHint` in `tools/list`. The rule: a tool is listed only if
/// no argument makes it write. A call that names its caller refreshes that
/// agent's last-seen stamp (the hub's own bookkeeping, not data a reviewer
/// cares about), so that alone does not disqualify a tool. Tools with a write
/// mode are left out even when most calls only read: `who` (claim, release,
/// handoff), `get_notifications` (prune, marks delivery), `manage_messages`,
/// `manage_work_intents`, `manage_leases`, `manage_dependencies`.
pub const READ_ONLY_TOOLS: &[&str] = &[
    "list_agents",
    "get_hand_backs",
    "get_agent_relations",
    "get_lock_status",
    "list_locks",
    "get_conflicts",
    "get_contention_hotspots",
    "status",
    "get_agent_status",
    "get_file_agent_map",
    "get_agent_tree",
    "query_tasks",
    "get_available_tasks",
    "get_pending_spawns",
    "is_subagent_stop_requested",
    "seal_check",
    "seal_ls",
    "plan_get",
    "validate_wave",
];

fn read_only(tool: &str, args: &Value) -> bool {
    match tool {
        name if READ_ONLY_TOOLS.contains(&name) => true,
        "get_notifications" => {
            args.get("prune_max_age_seconds").is_none()
                && args.get("prune_max_entries").is_none()
                && opt_f(args, "timeout_s", 0.0) <= 0.0
        }
        "manage_messages" => args.get("action").and_then(Value::as_str) == Some("get"),
        "manage_work_intents" => args.get("action").and_then(Value::as_str) == Some("get"),
        "manage_dependencies" => matches!(
            args.get("mode").and_then(Value::as_str),
            Some("check" | "blockers" | "assert" | "list")
        ),
        "manage_leases" => matches!(
            args.get("action").and_then(Value::as_str),
            Some("leader" | "get")
        ),
        "session_outcome" => matches!(
            args.get("action").and_then(Value::as_str),
            Some("check_resume" | "check_generation" | "get" | "list")
        ),
        "check_scope_expansion" => args.get("apply").and_then(Value::as_bool) != Some(true),
        "wave_barrier" => matches!(
            args.get("action").and_then(Value::as_str),
            None | Some("status")
        ),
        _ => false,
    }
}

/// True for calls that wait (poll until something happens or a timeout).
/// `acquire_lock` from its arguments: one path as in 0.8.0, or a list of
/// paths taken in one transaction (`act_lock::acquire_many`).
fn acquire_from_args(
    state: &mut db::State,
    args: &Value,
    root: Option<&Path>,
    attempt: i64,
) -> Result<Value, String> {
    let agent_id = need_str(args, "agent_id")?;
    let lock_type = opt_str(args, "lock_type").unwrap_or("exclusive");
    let ttl = opt_f(args, "ttl", act_lock::default_ttl());
    let force = opt_bool(args, "force", false);
    let region = (opt_i(args, "region_start"), opt_i(args, "region_end"));
    match args.get("document_path") {
        Some(Value::Array(items)) => {
            let paths = act_lock::path_list("acquire_lock", items, region, root)?;
            let best_effort = opt_bool(args, "best_effort", false);
            Ok(act_lock::acquire_many(
                state,
                &paths,
                agent_id,
                lock_type,
                ttl,
                force,
                region,
                best_effort,
                root,
                attempt,
            ))
        }
        _ => Ok(act_lock::acquire(
            state,
            need_str(args, "document_path")?,
            agent_id,
            lock_type,
            ttl,
            force,
            region.0,
            region.1,
            root,
            attempt,
        )),
    }
}

pub fn blocks(tool: &str, args: &Value) -> bool {
    match tool {
        "acquire_lock" => opt_bool(args, "retry", false),
        "get_notifications" => opt_f(args, "timeout_s", 0.0) > 0.0,
        "wait_for_task"
        | "wait_for_locks"
        | "await_agent"
        | "await_subagent_registration"
        | "await_subagent_stopped"
        | "wait_for_broadcast_acks" => true,
        "wait_for_handoff" => opt_str(args, "mode").unwrap_or("completion") == "completion",
        _ => false,
    }
}

fn who_arguments(args: &Value) -> Result<(), String> {
    if let Some(ttl) = args.get("ttl") {
        if !matches!(ttl, Value::Null) {
            let Some(number) = ttl.as_f64() else {
                return Err(format!(
                    "ttl must be of type 'number' (got '{}')",
                    ttl.py_type_name()
                ));
            };
            if number < 0.0 {
                return Err(format!("{number} is less than the minimum of 0"));
            }
        }
    }
    Ok(())
}

/// How long Python's `_hybrid_wait` blocks on its in-process event bus.
pub const HYBRID_BUS_WAIT_S: f64 = 0.05;

fn notification_window(
    state: &crate::db::State,
    opened_at: f64,
    exclude: Option<&str>,
    limit: i64,
) -> Vec<Value> {
    // Same window as Python's hybrid wait: events from the last second, not older rows.
    let since = opened_at - 1.0;
    let mut rows: Vec<_> = state
        .notifications
        .iter()
        .filter(|row| row.created_at > since)
        .filter(|row| exclude.map(|id| row.agent_id != id).unwrap_or(true))
        .collect();
    rows.sort_by(|a, b| b.id.cmp(&a.id));
    if limit >= 0 {
        rows.truncate(limit as usize);
    }
    rows.iter()
        .map(|row| {
            json::obj(vec![
                ("id", json::i(row.id)),
                ("document_path", json::s(&row.document_path)),
                ("change_type", json::s(&row.change_type)),
                ("agent_id", json::s(&row.agent_id)),
                ("worktree_root", json::opt_string(&row.worktree_root)),
                ("created_at", json::f(row.created_at)),
            ])
        })
        .collect()
}

fn waited(start: std::time::Instant) -> f64 {
    start.elapsed().as_secs_f64()
}

/// The longest any call may wait, in seconds: 600, or
/// `COORDINATIONHUB_MAX_WAIT_S` when that is lower and positive.
pub fn max_wait_s() -> f64 {
    let asked = util::env_f64("COORDINATIONHUB_MAX_WAIT_S", MAX_WAIT_S);
    if asked > 0.0 && asked < MAX_WAIT_S {
        asked
    } else {
        MAX_WAIT_S
    }
}

pub const MAX_WAIT_S: f64 = 600.0;

/// The timeout argument of a waiting tool: its name, how many of its units
/// make a second, and its default.
fn wait_timeout(tool: &str) -> (&'static str, f64, f64) {
    match tool {
        "acquire_lock" => ("timeout_ms", 1000.0, 5000.0),
        "get_notifications" => ("timeout_s", 1.0, 0.0),
        "wait_for_task" | "await_agent" => ("timeout_s", 1.0, 60.0),
        "await_subagent_registration" => ("timeout", 1.0, 300.0),
        "await_subagent_stopped" => ("timeout", 1.0, 30.0),
        _ => ("timeout_s", 1.0, 30.0),
    }
}

/// Adds `locks_expiring` and `locks_expired` for the calling agent
/// (`agent_id`) to a `get_notifications` reply, when there are any.
fn with_lock_warnings(value: &mut Value, state: &crate::db::State, args: &Value) {
    let Some(agent) = opt_str(args, "agent_id") else {
        return;
    };
    let (soon, gone) = act_lock::warnings(state, agent, util::now());
    if let Value::Object(pairs) = value {
        if !soon.is_empty() {
            pairs.push(("locks_expiring".into(), json::arr(soon)));
        }
        if !gone.is_empty() {
            pairs.push(("locks_expired".into(), json::arr(gone)));
        }
    }
}

/// Names the agents `list_agents` left out for being quiet, so an empty
/// list during long builds is not mistaken for an empty swarm.
fn with_quiet(value: &mut Value, quiet: Vec<String>, stale: f64) {
    if quiet.is_empty() {
        return;
    }
    if let Value::Object(pairs) = value {
        let hint = format!(
            "{} registered agent(s) sent no heartbeat for over {} s and are hidden (busy in a long build, or gone without deregistering); pass active_only=false to list them. A heartbeat makes an agent active again.",
            quiet.len(),
            json::py_repr(&json::f(stale))
        );
        pairs.push(("stale_hidden".into(), json::string_list(&quiet)));
        pairs.push(("hint".into(), json::s(hint)));
    }
}

fn need_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing {key}"))
}
fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    match args.get(key) {
        Some(Value::Null) | None => None,
        Some(other) => other.as_str(),
    }
}
fn opt_bool(args: &Value, key: &str, default: bool) -> bool {
    match args.get(key) {
        Some(Value::Bool(v)) => *v,
        _ => default,
    }
}
fn opt_f(args: &Value, key: &str, default: f64) -> f64 {
    args.get(key).and_then(Value::as_f64).unwrap_or(default)
}
fn opt_value<'a>(args: &'a Value, key: &str) -> Option<&'a Value> {
    match args.get(key) {
        Some(Value::Null) | None => None,
        Some(other) => Some(other),
    }
}
fn opt_f_opt(args: &Value, key: &str) -> Option<f64> {
    match args.get(key) {
        Some(Value::Null) | None => None,
        Some(other) => other.as_f64(),
    }
}
fn opt_i(args: &Value, key: &str) -> Option<i64> {
    match args.get(key) {
        Some(Value::Null) | None => None,
        Some(other) => other.as_i64(),
    }
}
fn need_i(args: &Value, key: &str) -> Result<i64, String> {
    opt_i(args, key).ok_or_else(|| format!("missing {key}"))
}
fn opt_strings(args: &Value, key: &str) -> Option<Vec<String>> {
    match args.get(key) {
        Some(Value::Null) | None => None,
        Some(Value::Array(items)) => Some(
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.to_string())
                .collect(),
        ),
        _ => None,
    }
}
