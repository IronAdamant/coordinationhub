//! How this server names its own tools in what it says. Behind Mem-Harness
//! (`MEM_HARNESS_TOOL_PREFIX`, for example `hub_`) an agent sees `acquire_lock`
//! as `hub_acquire_lock`, so a hint that says `acquire_lock` sends it to a
//! tool that does not exist. A hint that points at a tool switched off in
//! this session is dropped instead.
//!
//! Only names with an underscore are rewritten: the one-word tools
//! (`heartbeat`, `status`, `broadcast`, `who`) are also ordinary words.

use crate::groups::{Surface, GROUPS};
use crate::json::Value;

/// The harness's prefix for this server's tools; empty when not set.
pub fn prefix() -> String {
    std::env::var("MEM_HARNESS_TOOL_PREFIX").unwrap_or_default()
}

/// True behind Mem-Harness.
pub fn behind_harness() -> bool {
    std::env::var("MEM_HARNESS")
        .map(|v| !v.is_empty() && v != "0")
        .unwrap_or(false)
}

/// A tool as the agent sees it.
pub fn tool(name: &str) -> String {
    format!("{}{name}", prefix())
}

fn is_word(ch: Option<char>) -> bool {
    ch.map(|c| c.is_ascii_alphanumeric() || c == '_')
        .unwrap_or(false)
}

/// The names with an underscore found in `text` as whole words, with the
/// byte range of each.
fn mentions(text: &str) -> Vec<(usize, usize, &'static str)> {
    let mut found = Vec::new();
    for (_, names) in GROUPS {
        for name in names.iter().filter(|name| name.contains('_')) {
            let mut from = 0;
            while let Some(at) = text[from..].find(name) {
                let start = from + at;
                let end = start + name.len();
                let before = text[..start].chars().next_back();
                let after = text[end..].chars().next();
                if !is_word(before) && !is_word(after) {
                    found.push((start, end, *name));
                }
                from = end;
            }
        }
    }
    found.sort();
    found
}

/// `text` with every underscore tool name given the harness prefix.
pub fn prefixed(text: &str, prefix: &str) -> String {
    if prefix.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + 16);
    let mut last = 0;
    for (start, end, _) in mentions(text) {
        if start < last {
            continue;
        }
        out.push_str(&text[last..start]);
        out.push_str(prefix);
        out.push_str(&text[start..end]);
        last = end;
    }
    out.push_str(&text[last..]);
    out
}

/// Whether `text` names a tool the surface hides.
pub fn names_hidden_tool(text: &str, surface: &Surface) -> bool {
    mentions(text)
        .iter()
        .any(|(_, _, name)| !surface.allows(name))
}

/// `text` cut before the clause that first names a hidden tool (the clause
/// starts after the last "; " or ", " before the mention), so an error never
/// sends an agent to a tool that is switched off.
pub fn without_hidden(text: &str, surface: &Surface) -> String {
    let Some((start, _, _)) = mentions(text)
        .into_iter()
        .find(|(_, _, name)| !surface.allows(name))
    else {
        return text.to_string();
    };
    let head = &text[..start];
    let cut = ["; ", ", "]
        .iter()
        .filter_map(|sep| head.rfind(sep))
        .max()
        .unwrap_or(0);
    let kept = head[..cut].trim_end();
    if kept.is_empty() {
        text.to_string()
    } else {
        kept.to_string()
    }
}

/// Fit a reply to this session: `hint` strings that name a hidden tool are
/// removed, and tool names in `hint`, `error` and `message` text get the
/// harness prefix.
pub fn adapt(value: &mut Value, surface: Option<&Surface>) {
    let prefix = prefix();
    adapt_with(value, surface, &prefix);
}

fn adapt_with(value: &mut Value, surface: Option<&Surface>, prefix: &str) {
    match value {
        Value::Object(pairs) => {
            if let Some(surface) = surface {
                pairs.retain(|(key, item)| {
                    !(key == "hint"
                        && item
                            .as_str()
                            .map(|t| names_hidden_tool(t, surface))
                            .unwrap_or(false))
                });
            }
            for (key, item) in pairs.iter_mut() {
                match item {
                    Value::String(text) if matches!(key.as_str(), "hint" | "error" | "message") => {
                        *text = prefixed(text, prefix);
                    }
                    other => adapt_with(other, surface, prefix),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                adapt_with(item, surface, prefix);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_get_the_prefix_only_as_whole_words() {
        let text = "call acquire_lock again, not my_acquire_lock or acquire_lock2; status stays";
        assert_eq!(
            prefixed(text, "hub_"),
            "call hub_acquire_lock again, not my_acquire_lock or acquire_lock2; status stays"
        );
        assert_eq!(prefixed(text, ""), text);
    }
}
