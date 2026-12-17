//! Seals and plan state: the `seals` tool group.
//!
//! A seal records where a piece of work lives (`ref`, `<tool>:<reference>`),
//! its Sigillum stamp, its owner and its state (`open`, `done`,
//! `superseded`). The plan is kept as seals with `plan:` refs:
//! `plan:objective`, `plan:next` and one `plan:superseded/<slug>` per area
//! that must not be resumed. `acquire_lock` refuses a path under such an
//! area (`superseded_for`), so the PreToolUse hook denies the write, and
//! `coordinationhub gate` answers the same question without changing
//! anything.
//!
//! Stamps come from the embedded Velum core subset (`crate::velum::stamp`).
//! The hub reads only `file:` refs itself; every other stamp is supplied by
//! the tool that owns the content.

use crate::db::{Seal, State};
use crate::json::{self, Value};
use crate::util;
use crate::velum::stamp::{hash, verify, Scheme, Stamp};
use std::path::{Path, PathBuf};

/// Most items one `seal_put` or `seal_check` call takes.
pub const MAX_ITEMS: usize = 500;
/// Longest `<reference>` part of a ref.
pub const MAX_REFERENCE: usize = 200;
/// Default and largest `seal_ls` page.
pub const DEFAULT_LIMIT: i64 = 200;
/// Most globs one superseded area holds.
pub const MAX_PATHS: usize = 100;
/// Longest objective, next step or reason, in characters.
pub const MAX_TEXT: usize = 2000;
/// Hard per-seam reopen cap (Contract 8): a second `SEAM_DEFECT_SIGNAL` on
/// the same `seam_id` transitions to `HALT_ESCALATE` instead of reopening.
pub const MAX_SEAM_REOPENS: i64 = 1;
/// Typed cross-wave defect signal name (Contract 8).
pub const SEAM_DEFECT_SIGNAL: &str = "SEAM_DEFECT_SIGNAL";

const PLAN_OBJECTIVE: &str = "plan:objective";
const PLAN_NEXT: &str = "plan:next";
const PLAN_SUPERSEDED: &str = "plan:superseded/";

// ------------------------------------------------------------------
// Checks
// ------------------------------------------------------------------

/// A slug: 1 to 64 of `a-z`, `0-9`, `-`, `_`, `.`, starting with a letter
/// or digit.
fn is_slug(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    text.len() <= 64
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && chars.all(|ch| {
            ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '-' | '_' | '.')
        })
}

/// Checks a ref, `<tool>:<reference>`, and returns its two parts.
pub fn check_ref<'a>(field: &str, text: &'a str) -> Result<(&'a str, &'a str), String> {
    const RULE: &str =
        "a ref is <tool>:<reference>, for example file:src/net/client.rs or libellus:main/retry-q";
    let Some((tool, reference)) = text.split_once(':') else {
        return Err(format!("{field} {text:?} has no ':': {RULE}"));
    };
    if !is_slug(tool) {
        return Err(format!(
            "{field} {text:?}: the tool part {tool:?} must be a slug (lower-case letters, digits, '-', '_' or '.', at most 64): {RULE}"
        ));
    }
    if reference.is_empty() {
        return Err(format!(
            "{field} {text:?}: the reference after ':' is empty: {RULE}"
        ));
    }
    let length = reference.chars().count();
    if length > MAX_REFERENCE {
        return Err(format!(
            "{field} {text:?}: the reference is {length} characters; at most {MAX_REFERENCE}"
        ));
    }
    if reference
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(format!(
            "{field} {text:?}: the reference holds whitespace or a control character; a ref is one word"
        ));
    }
    Ok((tool, reference))
}

fn check_stamp(field: &str, text: &str) -> Result<Stamp, String> {
    Stamp::parse(text).map_err(|err| {
        format!("{field} is not a Sigillum stamp: {err}. Pass the whole stamp, for example sha256-c1:<64 hex>")
    })
}

/// One line of text, at most `MAX_TEXT` characters.
fn check_line(field: &str, text: &str) -> Result<(), String> {
    if text
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
    {
        return Err(format!(
            "{field} must be one line of text (it holds a line break or control character)"
        ));
    }
    let length = text.chars().count();
    if length > MAX_TEXT {
        return Err(format!(
            "{field} is {length} characters; at most {MAX_TEXT}"
        ));
    }
    Ok(())
}

// ------------------------------------------------------------------
// Lineage
// ------------------------------------------------------------------

fn parent_of<'a>(state: &'a State, agent: &str) -> Option<&'a str> {
    if let Some(row) = state.agent(agent) {
        if let Some(parent) = row.parent_id.as_deref() {
            return Some(parent);
        }
    }
    state
        .lineage
        .iter()
        .find(|row| row.child_id == agent)
        .map(|row| row.parent_id.as_str())
}

/// A root agent: registered with the hub, with no parent in its lineage.
pub fn is_root(state: &State, agent: &str) -> bool {
    state.agent(agent).is_some() && parent_of(state, agent).is_none()
}

/// True when `ancestor` is a parent, grandparent, ... of `agent`.
fn is_ancestor(state: &State, ancestor: &str, agent: &str) -> bool {
    let mut seen: Vec<&str> = vec![agent];
    let mut at = agent;
    while let Some(parent) = parent_of(state, at) {
        if parent == ancestor {
            return true;
        }
        if seen.contains(&parent) {
            return false;
        }
        seen.push(parent);
        at = parent;
    }
    false
}

/// Who may change a seal owned by `owner`: the owner, an ancestor of the
/// owner, or a root agent.
fn may_change(state: &State, agent: &str, owner: &str) -> bool {
    agent == owner || is_ancestor(state, agent, owner) || is_root(state, agent)
}

fn root_only(state: &State, tool: &str, agent: &str) -> Result<(), String> {
    if state.agent(agent).is_none() {
        return Err(format!(
            "{tool}: only a root agent may change the plan, and {agent:?} is not registered. Register it first with register_agent (no parent_id), or ask the lead agent to call {tool}; plan_get reads the plan"
        ));
    }
    if let Some(parent) = parent_of(state, agent) {
        return Err(format!(
            "{tool}: only a root agent may change the plan; {agent:?} has parent {parent:?}. Ask your lead to call {tool}, or read the plan with plan_get"
        ));
    }
    Ok(())
}

// ------------------------------------------------------------------
// Files
// ------------------------------------------------------------------

/// The file a `file:` reference names: absolute as given, else under the
/// project root (or the working directory without one).
fn file_path(reference: &str, root: Option<&Path>) -> PathBuf {
    let path = Path::new(reference);
    if path.is_absolute() {
        return path.to_path_buf();
    }
    match root {
        Some(root) => root.join(reference),
        None => std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(reference),
    }
}

/// The current stamp of a `file:` reference under `scheme`.
fn file_stamp(reference: &str, scheme: Scheme, root: Option<&Path>) -> Result<Stamp, String> {
    let path = file_path(reference, root);
    let bytes =
        std::fs::read(&path).map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    hash(&bytes, scheme).map_err(|err| format!("{}: {err}", path.display()))
}

/// Whether a `file:` reference still matches `stamp`; the actual stamp, or
/// the reason it could not be read.
fn file_matches(
    reference: &str,
    stamp: &Stamp,
    root: Option<&Path>,
) -> Result<(bool, Stamp), String> {
    let path = file_path(reference, root);
    let bytes =
        std::fs::read(&path).map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    let verdict = verify(&bytes, stamp).map_err(|err| format!("{}: {err}", path.display()))?;
    Ok((verdict.matches, verdict.actual))
}

/// A deliverable, `<ref>@<stamp>`, split and checked.
fn check_deliverable(field: &str, text: &str) -> Result<(String, Stamp), String> {
    let Some((reference, stamp)) = text.rsplit_once('@') else {
        return Err(format!(
            "{field} {text:?} has no '@': a deliverable is <ref>@<stamp>, for example file:src/x.rs@sha256-c1:<64 hex>"
        ));
    };
    check_ref(field, reference)?;
    let stamp = check_stamp(field, stamp)?;
    Ok((reference.to_string(), stamp))
}

// ------------------------------------------------------------------
// Rows
// ------------------------------------------------------------------

fn seal_value(row: &Seal) -> Value {
    let mut pairs = vec![
        ("ref", json::s(&row.seal_ref)),
        ("stamp", json::s(&row.stamp)),
        ("owner", json::s(&row.owner)),
        ("state", json::s(&row.state)),
    ];
    if let Some(by) = &row.replaced_by {
        pairs.push(("replaced_by", json::s(by)));
    }
    if !row.delivers.is_empty() {
        pairs.push(("delivers", json::string_list(&row.delivers)));
    }
    if let Some(text) = &row.text {
        pairs.push(("text", json::s(text)));
    }
    if !row.paths.is_empty() {
        pairs.push(("paths", json::string_list(&row.paths)));
    }
    if let Some(reason) = &row.reason {
        pairs.push(("reason", json::s(reason)));
    }
    pairs.push(("created_at", json::f(row.created_at)));
    pairs.push(("updated_at", json::f(row.updated_at)));
    pairs.push(("updated_by", json::s(&row.updated_by)));
    json::obj(pairs)
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    match args.get(key) {
        None | Some(Value::Null) => None,
        Some(other) => other.as_str(),
    }
}

fn need<'a>(tool: &str, args: &'a Value, key: &str) -> Result<&'a str, String> {
    arg_str(args, key)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| format!("{tool}: {key} is required"))
}

fn items<'a>(tool: &str, args: &'a Value) -> Result<&'a [Value], String> {
    let Some(list) = args.get("items").and_then(Value::as_array) else {
        return Err(format!(
            "{tool}: items is required: a list of objects, each with a ref"
        ));
    };
    if list.is_empty() {
        return Err(format!(
            "{tool}: items is an empty list; pass at least one item"
        ));
    }
    if list.len() > MAX_ITEMS {
        return Err(format!(
            "{tool}: items lists {} entries; at most {MAX_ITEMS} fit in one call, so split the list",
            list.len()
        ));
    }
    Ok(list)
}

// ------------------------------------------------------------------
// seal_put
// ------------------------------------------------------------------

/// One checked `seal_put` item, ready to write.
struct Put {
    seal_ref: String,
    stamp: String,
    state: String,
    replaced_by: Option<String>,
    delivers: Vec<String>,
}

/// `seal_put`: creates or updates seals. Every item is checked first; one
/// bad item writes none.
pub fn seal_put(state: &mut State, args: &Value, root: Option<&Path>) -> Result<Value, String> {
    const TOOL: &str = "seal_put";
    let agent = need(TOOL, args, "agent_id")?;
    let list = items(TOOL, args)?;
    let mut puts: Vec<Put> = Vec::with_capacity(list.len());
    for (index, item) in list.iter().enumerate() {
        let at = format!("items[{index}]");
        if !matches!(item, Value::Object(_)) {
            return Err(format!("{TOOL}: {at} must be an object with ref and stamp"));
        }
        let Some(seal_ref) = arg_str(item, "ref") else {
            return Err(format!("{TOOL}: {at}.ref is required"));
        };
        let (tool, _) = check_ref(&format!("{TOOL}: {at}.ref"), seal_ref)?;
        if tool == "plan" {
            return Err(format!(
                "{TOOL}: {at}.ref {seal_ref:?}: plan: refs are kept by plan_set and plan_supersede only"
            ));
        }
        if puts.iter().any(|put| put.seal_ref == seal_ref) {
            return Err(format!(
                "{TOOL}: {at}.ref {seal_ref:?} appears twice in one call; pass each ref once"
            ));
        }
        let Some(stamp) = arg_str(item, "stamp") else {
            return Err(format!(
                "{TOOL}: {at}.stamp is required: the ref's current Sigillum stamp"
            ));
        };
        let stamp = check_stamp(&format!("{TOOL}: {at}.stamp"), stamp)?.to_string();
        let seal_state = arg_str(item, "state").unwrap_or("open");
        if !matches!(seal_state, "open" | "done" | "superseded") {
            return Err(format!(
                "{TOOL}: {at}.state must be one of open, done, superseded (got {seal_state:?})"
            ));
        }
        let replaced_by = arg_str(item, "replaced_by");
        match (seal_state, replaced_by) {
            ("superseded", None) => {
                return Err(format!(
                    "{TOOL}: {at}: state superseded needs replaced_by, the ref of what replaces it"
                ))
            }
            ("superseded", Some(by)) => {
                check_ref(&format!("{TOOL}: {at}.replaced_by"), by)?;
            }
            (_, Some(_)) => {
                return Err(format!(
                "{TOOL}: {at}: replaced_by goes only with state superseded (state is {seal_state})"
            ))
            }
            _ => {}
        }
        let delivers: Vec<String> = match item.get("delivers") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(entries)) => {
                let mut out = Vec::with_capacity(entries.len());
                for (n, entry) in entries.iter().enumerate() {
                    let field = format!("{TOOL}: {at}.delivers[{n}]");
                    let Some(text) = entry.as_str() else {
                        return Err(format!("{field} must be a string, <ref>@<stamp>"));
                    };
                    let (reference, stamp) = check_deliverable(&field, text)?;
                    if let Some(path) = reference.strip_prefix("file:") {
                        let (matches, actual) = file_matches(path, &stamp, root)
                            .map_err(|err| format!("{field}: {err}"))?;
                        if !matches {
                            return Err(format!(
                                "{field}: {reference} does not match the stamp given; its stamp now is {actual}. Seal what is on disk, or finish the file first"
                            ));
                        }
                    }
                    out.push(format!("{reference}@{stamp}"));
                }
                out
            }
            Some(other) => {
                return Err(format!(
                    "{TOOL}: {at}.delivers must be a list of <ref>@<stamp> strings (got {})",
                    other.py_type_name()
                ))
            }
        };
        if seal_state == "done" && delivers.is_empty() {
            return Err(format!(
                "{TOOL}: {at}: state done needs delivers, a non-empty list of <ref>@<stamp> (file:src/x.rs@sha256-c1:...), so done is always checkable"
            ));
        }
        if seal_state != "done" && !delivers.is_empty() {
            return Err(format!(
                "{TOOL}: {at}: delivers goes only with state done (state is {seal_state})"
            ));
        }
        let existing = state.seals.iter().find(|row| row.seal_ref == seal_ref);
        if let Some(expect) = arg_str(item, "expect") {
            let expect = check_stamp(&format!("{TOOL}: {at}.expect"), expect)?.to_string();
            match existing {
                None => {
                    return Err(format!(
                        "{TOOL}: {at}: expect {expect} but {seal_ref} has no seal yet; omit expect to create it"
                    ))
                }
                Some(row) if row.stamp != expect => {
                    return Err(format!(
                        "{TOOL}: {at}: {seal_ref} changed since you read it: expect {expect}, current stamp {} (set by {}). Read it again (seal_check) and retry with expect set to the current stamp",
                        row.stamp, row.updated_by
                    ))
                }
                _ => {}
            }
        }
        if let Some(row) = existing {
            if !may_change(state, agent, &row.owner) {
                return Err(format!(
                    "{TOOL}: {at}: {seal_ref} is owned by {}; only its owner, an ancestor of the owner or a root agent may change it. Message {} (send_message) instead",
                    row.owner, row.owner
                ));
            }
        }
        puts.push(Put {
            seal_ref: seal_ref.to_string(),
            stamp,
            state: seal_state.to_string(),
            replaced_by: replaced_by.map(str::to_string),
            delivers,
        });
    }
    let now = util::now();
    let mut sealed = Vec::with_capacity(puts.len());
    for put in puts {
        let owner = match state
            .seals
            .iter_mut()
            .find(|row| row.seal_ref == put.seal_ref)
        {
            Some(row) => {
                row.stamp = put.stamp;
                row.state = put.state;
                row.replaced_by = put.replaced_by;
                row.delivers = put.delivers;
                row.updated_at = now;
                row.updated_by = agent.to_string();
                sealed.push(row_reply(row));
                continue;
            }
            None => agent.to_string(),
        };
        let row = Seal {
            seal_ref: put.seal_ref,
            stamp: put.stamp,
            owner,
            state: put.state,
            replaced_by: put.replaced_by,
            delivers: put.delivers,
            text: None,
            paths: Vec::new(),
            reason: None,
            created_at: now,
            updated_at: now,
            updated_by: agent.to_string(),
        };
        sealed.push(row_reply(&row));
        state.seals.push(row);
    }
    Ok(json::obj(vec![("sealed", json::arr(sealed))]))
}

fn row_reply(row: &Seal) -> Value {
    json::obj(vec![
        ("ref", json::s(&row.seal_ref)),
        ("stamp", json::s(&row.stamp)),
        ("state", json::s(&row.state)),
        ("owner", json::s(&row.owner)),
    ])
}

// ------------------------------------------------------------------
// seal_check
// ------------------------------------------------------------------

/// `seal_check`: compares the stamps a caller holds with the seals.
pub fn seal_check(state: &State, args: &Value, root: Option<&Path>) -> Result<Value, String> {
    const TOOL: &str = "seal_check";
    let list = items(TOOL, args)?;
    let mut asks: Vec<(&str, Option<Stamp>)> = Vec::with_capacity(list.len());
    for (index, item) in list.iter().enumerate() {
        let at = format!("items[{index}]");
        if !matches!(item, Value::Object(_)) {
            return Err(format!("{TOOL}: {at} must be an object with a ref"));
        }
        let Some(seal_ref) = arg_str(item, "ref") else {
            return Err(format!("{TOOL}: {at}.ref is required"));
        };
        let (tool, _) = check_ref(&format!("{TOOL}: {at}.ref"), seal_ref)?;
        let stamp = match arg_str(item, "stamp") {
            Some(text) => Some(check_stamp(&format!("{TOOL}: {at}.stamp"), text)?),
            None if tool == "file" || tool == "plan" => None,
            None => {
                return Err(format!(
                    "{TOOL}: {at}: stamp is required for a {tool}: ref; the hub hashes only file: refs itself. Pass the stamp you were given"
                ))
            }
        };
        asks.push((seal_ref, stamp));
    }
    let mut results = Vec::with_capacity(asks.len());
    for (seal_ref, held) in asks {
        let Some(row) = state.seals.iter().find(|row| row.seal_ref == seal_ref) else {
            results.push(json::obj(vec![
                ("ref", json::s(seal_ref)),
                ("status", json::s("unknown")),
            ]));
            continue;
        };
        let stored = Stamp::parse(&row.stamp).ok();
        let mut missing: Option<String> = None;
        let held = match held {
            Some(stamp) => Some(stamp),
            None => match seal_ref.strip_prefix("file:") {
                Some(path) => {
                    let scheme = stored.map(|stamp| stamp.scheme).unwrap_or(Scheme::C1);
                    match file_stamp(path, scheme, root) {
                        Ok(stamp) => Some(stamp),
                        Err(err) => {
                            missing = Some(err);
                            None
                        }
                    }
                }
                // A plan: ref with no stamp is reported as it stands.
                None => stored,
            },
        };
        let status = if row.state == "superseded" {
            "superseded"
        } else if held.is_some() && held == stored {
            "current"
        } else {
            "stale"
        };
        let mut pairs = vec![
            ("ref", json::s(seal_ref)),
            ("status", json::s(status)),
            ("stamp", json::s(&row.stamp)),
            ("owner", json::s(&row.owner)),
            ("state", json::s(&row.state)),
        ];
        if let Some(by) = &row.replaced_by {
            pairs.push(("replaced_by", json::s(by)));
        }
        pairs.push(("updated_by", json::s(&row.updated_by)));
        if let Some(err) = missing {
            pairs.push(("error", json::s(err)));
        }
        if row.state == "done" {
            let changed = changed_deliverables(row, root);
            if !changed.is_empty() {
                pairs.push(("delivers_changed", json::arr(changed)));
            }
        }
        results.push(json::obj(pairs));
    }
    Ok(json::obj(vec![("results", json::arr(results))]))
}

/// The `file:` deliverables of a done seal whose current stamp differs from
/// the one sealed (or that can no longer be read).
fn changed_deliverables(row: &Seal, root: Option<&Path>) -> Vec<Value> {
    let mut out = Vec::new();
    for entry in &row.delivers {
        let Some((reference, stamp)) = entry.rsplit_once('@') else {
            continue;
        };
        let Some(path) = reference.strip_prefix("file:") else {
            continue;
        };
        let Ok(sealed) = Stamp::parse(stamp) else {
            continue;
        };
        match file_matches(path, &sealed, root) {
            Ok((true, _)) => {}
            Ok((false, actual)) => out.push(json::obj(vec![
                ("ref", json::s(reference)),
                ("sealed", json::s(stamp)),
                ("stamp", json::s(actual.to_string())),
            ])),
            Err(err) => out.push(json::obj(vec![
                ("ref", json::s(reference)),
                ("sealed", json::s(stamp)),
                ("error", json::s(err)),
            ])),
        }
    }
    out
}

// ------------------------------------------------------------------
// seal_ls
// ------------------------------------------------------------------

/// `seal_ls`: seals by owner, state or ref prefix, newest first.
pub fn seal_ls(state: &State, args: &Value) -> Result<Value, String> {
    let owner = arg_str(args, "owner");
    let wanted = arg_str(args, "state");
    if let Some(wanted) = wanted {
        if !matches!(wanted, "open" | "done" | "superseded") {
            return Err(format!(
                "seal_ls: state must be one of open, done, superseded (got {wanted:?})"
            ));
        }
    }
    let prefix = arg_str(args, "prefix").unwrap_or("");
    let limit = match args.get("limit") {
        None | Some(Value::Null) => DEFAULT_LIMIT,
        Some(other) => other.as_i64().unwrap_or(DEFAULT_LIMIT),
    };
    if limit < 1 {
        return Err(format!("seal_ls: limit must be 1 or more (got {limit})"));
    }
    let mut rows: Vec<&Seal> = state
        .seals
        .iter()
        .filter(|row| owner.map(|owner| row.owner == owner).unwrap_or(true))
        .filter(|row| wanted.map(|wanted| row.state == wanted).unwrap_or(true))
        .filter(|row| row.seal_ref.starts_with(prefix))
        .collect();
    rows.sort_by(|a, b| {
        b.updated_at
            .partial_cmp(&a.updated_at)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.seal_ref.cmp(&b.seal_ref))
    });
    let more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    let mut pairs = vec![(
        "seals",
        json::arr(rows.into_iter().map(seal_value).collect()),
    )];
    if more {
        pairs.push(("more", json::b(true)));
    }
    Ok(json::obj(pairs))
}

// ------------------------------------------------------------------
// Plan
// ------------------------------------------------------------------

fn plan_text_of(state: &State, seal_ref: &str) -> String {
    state
        .seals
        .iter()
        .find(|row| row.seal_ref == seal_ref)
        .and_then(|row| row.text.clone())
        .unwrap_or_default()
}

fn superseded_rows(state: &State) -> Vec<&Seal> {
    let mut rows: Vec<&Seal> = state
        .seals
        .iter()
        .filter(|row| row.seal_ref.starts_with(PLAN_SUPERSEDED))
        .collect();
    rows.sort_by(|a, b| a.seal_ref.cmp(&b.seal_ref));
    rows
}

fn slug_of(row: &Seal) -> &str {
    row.seal_ref
        .strip_prefix(PLAN_SUPERSEDED)
        .unwrap_or(&row.seal_ref)
}

/// One superseded line of the canonical plan text, newline included.
fn superseded_line(slug: &str, paths: &[String], replaced_by: &str, reason: &str) -> String {
    format!(
        "superseded {slug}: paths={}; replaced_by={replaced_by}; reason={reason}\n",
        paths.join(",")
    )
}

/// The canonical plan text the plan stamp is taken over.
pub fn plan_text(state: &State) -> String {
    let mut text = format!(
        "objective: {}\nnext: {}\n",
        plan_text_of(state, PLAN_OBJECTIVE),
        plan_text_of(state, PLAN_NEXT)
    );
    for row in superseded_rows(state) {
        text.push_str(&superseded_line(
            slug_of(row),
            &row.paths,
            row.replaced_by.as_deref().unwrap_or(""),
            row.reason.as_deref().unwrap_or(""),
        ));
    }
    text
}

fn c1(text: &str) -> String {
    // c1 fails only on bytes that are not UTF-8, and a str always is.
    hash(text.as_bytes(), Scheme::C1)
        .map(|stamp| stamp.to_string())
        .unwrap_or_default()
}

/// The plan stamp: the `sha256-c1` stamp of `plan_text`.
pub fn plan_stamp(state: &State) -> String {
    c1(&plan_text(state))
}

/// `plan_get`: objective, next step, superseded areas and the plan stamp.
pub fn plan_get(state: &State) -> Value {
    let plan_rows = state
        .seals
        .iter()
        .filter(|row| row.seal_ref.starts_with("plan:"));
    let updated = plan_rows
        .map(|row| row.updated_at)
        .fold(None, |most: Option<f64>, at| {
            Some(most.map(|most| most.max(at)).unwrap_or(at))
        });
    let text = |seal_ref: &str| {
        state
            .seals
            .iter()
            .find(|row| row.seal_ref == seal_ref)
            .and_then(|row| row.text.clone())
            .map(json::s)
            .unwrap_or(Value::Null)
    };
    let superseded: Vec<Value> = superseded_rows(state)
        .into_iter()
        .map(|row| {
            json::obj(vec![
                ("slug", json::s(slug_of(row))),
                ("paths", json::string_list(&row.paths)),
                ("replaced_by", json::opt_string(&row.replaced_by)),
                ("reason", json::opt_string(&row.reason)),
                ("owner", json::s(&row.owner)),
                ("updated_at", json::f(row.updated_at)),
            ])
        })
        .collect();
    json::obj(vec![
        ("objective", text(PLAN_OBJECTIVE)),
        ("next_step", text(PLAN_NEXT)),
        ("superseded", json::arr(superseded)),
        ("plan_stamp", json::s(plan_stamp(state))),
        ("updated_at", json::opt_f(updated)),
    ])
}

fn check_plan_expect(state: &State, tool: &str, args: &Value) -> Result<(), String> {
    let Some(expect) = arg_str(args, "expect") else {
        return Ok(());
    };
    let expect = check_stamp(&format!("{tool}: expect"), expect)?.to_string();
    let current = plan_stamp(state);
    if expect != current {
        return Err(format!(
            "{tool}: the plan changed since you read it: expect {expect}, plan stamp now {current}. Read it again with plan_get and retry"
        ));
    }
    Ok(())
}

/// Writes a plan seal: a new row, or the row replaced with its creation
/// time kept.
fn put_plan_row(state: &mut State, row: Seal) {
    match state
        .seals
        .iter_mut()
        .find(|item| item.seal_ref == row.seal_ref)
    {
        Some(item) => {
            let created_at = item.created_at;
            *item = Seal { created_at, ..row };
        }
        None => state.seals.push(row),
    }
}

fn text_row(seal_ref: &str, text: &str, agent: &str, now: f64) -> Seal {
    Seal {
        seal_ref: seal_ref.to_string(),
        stamp: c1(text),
        owner: agent.to_string(),
        state: "open".into(),
        replaced_by: None,
        delivers: Vec::new(),
        text: Some(text.to_string()),
        paths: Vec::new(),
        reason: None,
        created_at: now,
        updated_at: now,
        updated_by: agent.to_string(),
    }
}

/// `plan_set`: the objective and the single next step. Root agents only.
pub fn plan_set(state: &mut State, args: &Value) -> Result<Value, String> {
    const TOOL: &str = "plan_set";
    let agent = need(TOOL, args, "agent_id")?;
    let objective = arg_str(args, "objective");
    let next = arg_str(args, "next_step");
    if let Some(text) = objective {
        check_line(&format!("{TOOL}: objective"), text)?;
    }
    if let Some(text) = next {
        check_line(&format!("{TOOL}: next_step"), text)?;
    }
    root_only(state, TOOL, agent)?;
    check_plan_expect(state, TOOL, args)?;
    let now = util::now();
    for (seal_ref, text) in [(PLAN_OBJECTIVE, objective), (PLAN_NEXT, next)] {
        let Some(text) = text else {
            continue;
        };
        if state
            .seals
            .iter()
            .any(|row| row.seal_ref == seal_ref && row.text.as_deref() == Some(text))
        {
            continue;
        }
        put_plan_row(state, text_row(seal_ref, text, agent, now));
    }
    Ok(plan_get(state))
}

/// A glob as stored: `/` separators, no leading `./` or `/`.
fn clean_glob(text: &str) -> String {
    let joined = text.replace('\\', "/");
    joined
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// `plan_supersede`: marks an area paused or superseded, or lifts the
/// mark. Root agents only.
pub fn plan_supersede(state: &mut State, args: &Value) -> Result<Value, String> {
    const TOOL: &str = "plan_supersede";
    let agent = need(TOOL, args, "agent_id")?;
    let slug = need(TOOL, args, "slug")?;
    if !is_slug(slug) {
        return Err(format!(
            "{TOOL}: slug {slug:?} must be 1 to 64 lower-case letters, digits, '-', '_' or '.', starting with a letter or digit (for example retry-v1)"
        ));
    }
    let seal_ref = format!("{PLAN_SUPERSEDED}{slug}");
    let lift = matches!(args.get("lift"), Some(Value::Bool(true)));
    if lift {
        root_only(state, TOOL, agent)?;
        check_plan_expect(state, TOOL, args)?;
        let before = state.seals.len();
        state.seals.retain(|row| row.seal_ref != seal_ref);
        if state.seals.len() == before {
            return Err(format!(
                "{TOOL}: no superseded area {slug:?} to lift; plan_get lists the areas"
            ));
        }
        return Ok(plan_get(state));
    }
    let replaced_by = need(TOOL, args, "replaced_by").map_err(|_| {
        format!("{TOOL}: replaced_by is required: the ref of what replaces this area (for example plan:objective or file:src/net/retry_v2.rs)")
    })?;
    check_ref(&format!("{TOOL}: replaced_by"), replaced_by)?;
    let reason = need(TOOL, args, "reason").map_err(|_| {
        format!("{TOOL}: reason is required: one line on why the area must not be resumed")
    })?;
    check_line(&format!("{TOOL}: reason"), reason)?;
    let mut paths: Vec<String> = Vec::new();
    match args.get("paths") {
        None | Some(Value::Null) => {}
        Some(Value::Array(entries)) => {
            if entries.len() > MAX_PATHS {
                return Err(format!(
                    "{TOOL}: paths lists {} globs; at most {MAX_PATHS}",
                    entries.len()
                ));
            }
            for (index, entry) in entries.iter().enumerate() {
                let field = format!("{TOOL}: paths[{index}]");
                let Some(text) = entry.as_str() else {
                    return Err(format!("{field} must be a string glob"));
                };
                check_line(&field, text)?;
                if text.contains(',') || text.contains(';') {
                    return Err(format!("{field} {text:?}: a glob may not hold ',' or ';'"));
                }
                let glob = clean_glob(text);
                if glob.is_empty() {
                    return Err(format!(
                        "{field} {text:?} names no path; pass a project-relative glob such as src/old/** or docs/*.md"
                    ));
                }
                if !paths.contains(&glob) {
                    paths.push(glob);
                }
            }
        }
        Some(other) => {
            return Err(format!(
                "{TOOL}: paths must be a list of globs (got {})",
                other.py_type_name()
            ))
        }
    }
    root_only(state, TOOL, agent)?;
    check_plan_expect(state, TOOL, args)?;
    let now = util::now();
    let line = superseded_line(slug, &paths, replaced_by, reason);
    let row = Seal {
        seal_ref,
        stamp: c1(&line),
        owner: agent.to_string(),
        state: "superseded".into(),
        replaced_by: Some(replaced_by.to_string()),
        delivers: Vec::new(),
        text: None,
        paths,
        reason: Some(reason.to_string()),
        created_at: now,
        updated_at: now,
        updated_by: agent.to_string(),
    };
    put_plan_row(state, row);
    Ok(plan_get(state))
}

// ------------------------------------------------------------------
// Globs and the gate
// ------------------------------------------------------------------

fn chars_eq(a: char, b: char) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        a.to_lowercase().eq(b.to_lowercase())
    } else {
        a == b
    }
}

/// `*` and `?` within one path segment.
fn segment_match(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || chars_eq(pattern[p], text[t])) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((sp, st)) = star {
            p = sp + 1;
            t = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

fn segments_match(pattern: &[&str], path: &[&str]) -> bool {
    // Iterative two-pointer match: linear in pattern + path even with many `**`.
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < path.len() {
        if p < pattern.len() && pattern[p] == "**" {
            star = Some((p, t));
            p += 1;
        } else if p < pattern.len() {
            let p_chars: Vec<char> = pattern[p].chars().collect();
            let t_chars: Vec<char> = path[t].chars().collect();
            if segment_match(&p_chars, &t_chars) {
                p += 1;
                t += 1;
            } else if let Some((sp, st)) = star {
                p = sp + 1;
                t = st + 1;
                star = Some((sp, st + 1));
            } else {
                return false;
            }
        } else if let Some((sp, st)) = star {
            p = sp + 1;
            t = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == "**" {
        p += 1;
    }
    p == pattern.len()
}

/// The segments of a project-relative path (`\` read as `/`, `./` and
/// empty segments dropped), or None for a path outside the project.
fn relative_segments(path: &str) -> Option<Vec<String>> {
    let joined = path.replace('\\', "/");
    let bytes = joined.as_bytes();
    let drive = bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic();
    if joined.starts_with('/') || drive {
        return None;
    }
    Some(
        joined
            .split('/')
            .filter(|segment| !segment.is_empty() && *segment != ".")
            .map(str::to_string)
            .collect(),
    )
}

/// True when the project-relative `path` is matched by `glob`, or lies
/// under a folder the glob matches. `*` and `?` stay within one segment;
/// `**` spans any number of segments, none included.
pub fn glob_covers(glob: &str, path: &str) -> bool {
    let Some(path) = relative_segments(path) else {
        return false;
    };
    let glob = clean_glob(glob);
    if glob.is_empty() || path.is_empty() {
        return false;
    }
    let pattern: Vec<&str> = glob.split('/').collect();
    let path: Vec<&str> = path.iter().map(String::as_str).collect();
    (1..=path.len()).any(|end| segments_match(&pattern, &path[..end]))
}

/// The superseded plan area a normalised, project-relative path lies under,
/// if any (the first by slug).
pub fn superseded_for<'a>(state: &'a State, norm: &str) -> Option<&'a Seal> {
    superseded_rows(state)
        .into_iter()
        .find(|row| row.paths.iter().any(|glob| glob_covers(glob, norm)))
}

/// The refusal text of a superseded area.
pub fn paused_text(row: &Seal) -> String {
    format!(
        "paused: do not resume; replaced by {} ({})",
        row.replaced_by.as_deref().unwrap_or("nothing named"),
        row.reason.as_deref().unwrap_or("no reason given")
    )
}

/// The `acquire_lock` refusal for a path under a superseded area.
pub fn refusal(row: &Seal, norm: &str) -> Value {
    json::obj(vec![
        ("acquired", json::b(false)),
        ("document_path", json::s(norm)),
        ("superseded", json::s(slug_of(row))),
        ("replaced_by", json::opt_string(&row.replaced_by)),
        ("reason", json::opt_string(&row.reason)),
        ("error", json::s(paused_text(row))),
    ])
}

// ------------------------------------------------------------------
// Cross-wave SEAM_DEFECT_SIGNAL (Contract 8)
// ------------------------------------------------------------------

/// Number of `SEAM_DEFECT_SIGNAL` reports already recorded for `seam_id`.
pub fn seam_reopen_count(state: &State, seam_id: &str) -> i64 {
    let mut count = 0_i64;
    let mut highest = 0_i64;
    for event in &state.hub_events {
        if event.topic != "seam.defect" {
            continue;
        }
        let Ok(payload) = json::parse_stored(&event.payload) else {
            continue;
        };
        if payload.get("seam_id").and_then(Value::as_str) != Some(seam_id) {
            continue;
        }
        count += 1;
        if let Some(n) = payload.get("reopen_count").and_then(Value::as_i64) {
            highest = highest.max(n);
        }
    }
    count.max(highest)
}

/// Root coordinator(s) to notify for a seam defect reported by `reporter`:
/// `reporter`'s own active root ancestor if registered beneath one, else active
/// root agents other than `reporter`. Never notifies `reporter` itself.
fn seam_root_targets(state: &State, reporter: &str) -> Vec<String> {
    let mut seen: Vec<&str> = vec![reporter];
    let mut cursor = reporter;
    while let Some(parent) = parent_of(state, cursor) {
        if seen.contains(&parent) {
            break;
        }
        seen.push(parent);
        cursor = parent;
    }
    if cursor != reporter
        && state
            .agent(cursor)
            .is_some_and(|agent| agent.status == "active")
    {
        return vec![cursor.to_string()];
    }
    let mut roots: Vec<String> = state
        .agents
        .iter()
        .filter(|a| a.status == "active" && is_root(state, &a.agent_id) && a.agent_id != reporter)
        .map(|a| a.agent_id.clone())
        .collect();
    roots.sort();
    roots.dedup();
    roots
}

/// Active peer agents (excluding `reporter` and `roots`) whose declared scope
/// or live locks overlap any glob in `affected_paths`.
fn affected_peers(
    state: &State,
    reporter: &str,
    roots: &[String],
    affected_paths: &[String],
    project_root: Option<&Path>,
) -> Vec<String> {
    let now = util::now();
    let mut peers: Vec<String> = Vec::new();
    for agent in &state.agents {
        let id = agent.agent_id.as_str();
        if agent.status != "active" || id == reporter || roots.iter().any(|r| r == id) {
            continue;
        }
        let scope_hit = crate::act_lock::agent_scope(state, id).iter().any(|glob| {
            affected_paths
                .iter()
                .any(|affected| crate::act_lock::globs_overlap(glob, affected, project_root))
        });
        let lock_hit = !scope_hit
            && state.locks.iter().any(|lock| {
                lock.locked_by == id
                    && lock.locked_at + lock.lock_ttl > now
                    && affected_paths.iter().any(|affected| {
                        crate::act_lock::globs_overlap(&lock.document_path, affected, project_root)
                    })
            });
        if scope_hit || lock_hit {
            peers.push(id.to_string());
        }
    }
    peers.sort();
    peers.dedup();
    peers
}

/// `seam_defect`: emits a typed `SEAM_DEFECT_SIGNAL` (Contract 8) from a
/// downstream agent, notifying root coordinator(s) to trigger `plan_supersede`
/// on affected peers while enforcing `reopen_count <= 1`. A second signal on
/// the same `seam_id` (`reopen_count >= 2`) refuses upstream reopening and
/// transitions to `HALT_ESCALATE` for human architect intervention.
pub fn seam_defect(state: &mut State, args: &Value, root: Option<&Path>) -> Result<Value, String> {
    const TOOL: &str = "seam_defect";
    let seam_id = need(TOOL, args, "seam_id")?;
    if !is_slug(seam_id) {
        return Err(format!(
            "{TOOL}: seam_id {seam_id:?} must be 1 to 64 lower-case letters, digits, '-', '_' or '.', starting with a letter or digit (for example memory-arena-lease-v1)"
        ));
    }
    let reporter = arg_str(args, "reporter_agent")
        .or_else(|| arg_str(args, "agent_id"))
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{TOOL}: reporter_agent is required"))?;
    check_line(&format!("{TOOL}: reporter_agent"), reporter)?;
    let reporter_wave = arg_str(args, "reporter_wave").filter(|s| !s.is_empty());
    if let Some(wave) = reporter_wave {
        check_line(&format!("{TOOL}: reporter_wave"), wave)?;
    }
    let conflicting_clause = need(TOOL, args, "conflicting_clause")?;
    check_line(&format!("{TOOL}: conflicting_clause"), conflicting_clause)?;
    let empirical_evidence = need(TOOL, args, "empirical_evidence")?;
    check_line(&format!("{TOOL}: empirical_evidence"), empirical_evidence)?;
    let proposed_contract_delta = need(TOOL, args, "proposed_contract_delta")?;
    check_line(
        &format!("{TOOL}: proposed_contract_delta"),
        proposed_contract_delta,
    )?;
    let mut affected_paths: Vec<String> = Vec::new();
    match args.get("affected_paths") {
        Some(Value::Array(entries)) => {
            if entries.is_empty() {
                return Err(format!(
                    "{TOOL}: affected_paths is empty; pass at least one project-relative path or glob"
                ));
            }
            if entries.len() > MAX_PATHS {
                return Err(format!(
                    "{TOOL}: affected_paths lists {} paths; at most {MAX_PATHS}",
                    entries.len()
                ));
            }
            for (index, entry) in entries.iter().enumerate() {
                let field = format!("{TOOL}: affected_paths[{index}]");
                let Some(text) = entry.as_str().filter(|s| !s.trim().is_empty()) else {
                    return Err(format!("{field} must be a non-empty string path or glob"));
                };
                check_line(&field, text)?;
                if text.contains(',') || text.contains(';') {
                    return Err(format!(
                        "{field} {text:?}: a path glob may not hold ',' or ';'"
                    ));
                }
                let cleaned = match root {
                    Some(project) => util::normalize_path(text, Some(project)),
                    None => clean_glob(text),
                };
                if cleaned.is_empty() {
                    return Err(format!(
                        "{field} {text:?} names no path; pass a project-relative path or glob"
                    ));
                }
                if !affected_paths.contains(&cleaned) {
                    affected_paths.push(cleaned);
                }
            }
        }
        None | Some(Value::Null) => {
            return Err(format!(
                "{TOOL}: affected_paths is required: a non-empty list of affected path globs"
            ));
        }
        Some(other) => {
            return Err(format!(
                "{TOOL}: affected_paths must be a list of paths (got {})",
                other.py_type_name()
            ));
        }
    }
    let supplied_reopen = match args.get("reopen_count") {
        None | Some(Value::Null) => None,
        Some(other) => {
            let Some(n) = other.as_i64() else {
                return Err(format!(
                    "{TOOL}: reopen_count must be an integer >= 1 (got {})",
                    other.py_type_name()
                ));
            };
            if n < 1 {
                return Err(format!("{TOOL}: reopen_count must be >= 1 (got {n})"));
            }
            Some(n)
        }
    };

    let prior = seam_reopen_count(state, seam_id);
    let reopen_count = (prior + 1).max(supplied_reopen.unwrap_or(0));
    let reopen_allowed = reopen_count <= MAX_SEAM_REOPENS;
    let action = if reopen_allowed {
        "REOPEN_UPSTREAM"
    } else {
        "HALT_ESCALATE"
    };
    let notified_roots = seam_root_targets(state, reporter);
    if notified_roots.is_empty() {
        // Nobody would read the signal: refuse it before anything is
        // recorded, so the seam's one reopen is not spent on it.
        return Err(format!(
            "{TOOL}: no root coordinator is registered to receive the signal (no active agent without a parent, and {reporter:?} has no registered ancestor); nothing was recorded and the reopen is not spent. Register the lead (register_agent with no parent_id) and signal again"
        ));
    }
    let peers = affected_peers(state, reporter, &notified_roots, &affected_paths, root);
    let suggested = reopen_allowed.then(|| {
        let reason = util::truncate(
            Some(format!(
                "{SEAM_DEFECT_SIGNAL} ({seam_id}): {conflicting_clause}"
            )),
            MAX_TEXT as i64,
        )
        .unwrap_or_default();
        json::obj(vec![
            ("slug", json::s(seam_id)),
            ("paths", json::string_list(&affected_paths)),
            ("replaced_by", json::s(format!("plan:seam/{seam_id}"))),
            ("reason", json::s(reason)),
        ])
    });
    let error_msg = (!reopen_allowed).then(|| {
        format!(
            "seam {seam_id:?} already reopened {prior} time(s) (reopen_count={reopen_count}, max_reopen_count={MAX_SEAM_REOPENS}); upstream reopen rejected — HALT_ESCALATE for human architect intervention"
        )
    });

    let build_payload = |with_meta: bool| -> Value {
        let mut pairs = vec![
            ("signal", json::s(SEAM_DEFECT_SIGNAL)),
            ("seam_id", json::s(seam_id)),
            ("reporter_agent", json::s(reporter)),
        ];
        if let Some(wave) = reporter_wave {
            pairs.push(("reporter_wave", json::s(wave)));
        }
        pairs.extend(vec![
            ("conflicting_clause", json::s(conflicting_clause)),
            ("empirical_evidence", json::s(empirical_evidence)),
            ("proposed_contract_delta", json::s(proposed_contract_delta)),
            ("affected_paths", json::string_list(&affected_paths)),
            ("reopen_count", json::i(reopen_count)),
        ]);
        if with_meta {
            pairs.push(("max_reopen_count", json::i(MAX_SEAM_REOPENS)));
            pairs.push(("reopen_allowed", json::b(reopen_allowed)));
            pairs.push(("action", json::s(action)));
            pairs.push(("affected_peers", json::string_list(&peers)));
            if let Some(plan_arg) = &suggested {
                pairs.push(("suggested_plan_supersede", plan_arg.clone()));
            }
            if !reopen_allowed {
                pairs.push(("escalate_human", json::b(true)));
            }
            if let Some(err) = &error_msg {
                pairs.push(("error", json::s(err)));
            }
        }
        json::obj(pairs)
    };

    let msg_payload = build_payload(true);
    let mut message_ids: Vec<Value> = Vec::with_capacity(notified_roots.len());
    for root_id in &notified_roots {
        let sent = crate::act_board::send_message(
            state,
            reporter,
            root_id,
            SEAM_DEFECT_SIGNAL,
            Some(&msg_payload),
            None,
            true,
        );
        if let Some(id) = sent.get("message_id").and_then(Value::as_i64) {
            message_ids.push(json::i(id));
        }
    }

    let mut event_payload = build_payload(false);
    if let Value::Object(pairs) = &mut event_payload {
        pairs.push(("action".into(), json::s(action)));
        pairs.push(("reopen_allowed".into(), json::b(reopen_allowed)));
        pairs.push(("notified_roots".into(), json::string_list(&notified_roots)));
        pairs.push(("affected_peers".into(), json::string_list(&peers)));
    }
    state.record_event("seam.defect", event_payload);

    let mut reply = build_payload(true);
    if let Value::Object(pairs) = &mut reply {
        pairs.push(("notified_roots".into(), json::string_list(&notified_roots)));
        pairs.push(("message_ids".into(), json::arr(message_ids)));
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(glob_covers("src/*.rs", "src/a.rs"));
        assert!(!glob_covers("src/*.rs", "src/net/a.rs"));
        assert!(glob_covers("src/**/*.rs", "src/a.rs"));
        assert!(glob_covers("src/**/*.rs", "src/net/deep/a.rs"));
        assert!(glob_covers("src/old/**", "src/old/x/y.rs"));
        assert!(glob_covers("src/old", "src/old/x/y.rs"));
        assert!(!glob_covers("src/old", "src/older/x.rs"));
        assert!(glob_covers("src/a?.rs", "src/ab.rs"));
        assert!(!glob_covers("src/a?.rs", "src/abc.rs"));
        assert!(glob_covers("./src\\legacy\\*", "src/legacy/x.rs"));
        assert!(glob_covers("src/legacy/*", ".\\src\\legacy\\x.rs"));
        assert!(glob_covers("**", "anything/at/all.md"));
        assert!(!glob_covers("src/**", "/abs/src/x.rs"));
        assert!(!glob_covers("src/**", "C:/work/src/x.rs"));
        assert!(glob_covers("*/retry_*.rs", "net/retry_v1.rs"));
        assert!(!glob_covers("docs/*.md", "docs"));
    }
}
