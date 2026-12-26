//! Shared Standalone Conventions for CoordinationHub:
//! - Dynamic git-root resolution with hard `$HOME` and filesystem-root refusal
//!   backed by embedded `velum::root` (`allow_home_root: true` opt-in override).
//! - Per-call MCP metadata extraction (`project_root`, `allow_home_root`,
//!   `verbose`, `max_bytes`) cleanly stripped before strict tool-schema checks.
//! - Compact-by-default JSON output shaping (`<= 3072` B default, opt-in
//!   `verbose: true`) backed by embedded `velum::compact`.

use crate::json::{self, Value};
use crate::util;
use crate::velum::compact::{self, CompactConfig};
use crate::velum::json::JsonValue;
use crate::velum::root::{self, RootError};
use std::path::{Path, PathBuf};

/// Default compact JSON byte ceiling (3 KiB, inside the 2-4 KB inline budget).
pub const DEFAULT_COMPACT_MAX_BYTES: usize = 3072;

/// Minimum caller-specified `max_bytes` accepted for compact output shaping.
const MIN_COMPACT_MAX_BYTES: usize = 128;

/// Per-call standalone options extracted from an MCP tool invocation.
#[derive(Clone, Debug)]
pub struct CallMeta {
    pub project_root: Option<PathBuf>,
    pub allow_home_root: bool,
    pub verbose: bool,
    pub max_bytes: usize,
}

impl Default for CallMeta {
    fn default() -> Self {
        Self {
            project_root: None,
            allow_home_root: false,
            verbose: false,
            max_bytes: DEFAULT_COMPACT_MAX_BYTES,
        }
    }
}

/// Resolves a project root from an explicit path (CLI `--project-root`, env, or
/// per-call MCP `project_root`) or from the process working directory.
///
/// First-principles invariant:
/// - Explicit `$HOME` (`C:\Users\*`, `/Users/*`, `/home/*`, `USERPROFILE`,
///   `HOME`), filesystem roots (`/`, `C:\`), and NTFS ADS paths are ALWAYS
///   hard-refused unless `allow_home_root == true`.
/// - When an explicit path sits inside a git repo (`.git` dir or worktree
///   `gitdir:` file), resolves to that enclosing git root; explicit non-git
///   project directories (such as isolated scratch dirs) remain usable after
///   passing `$HOME`/root validation.
/// - When no explicit path is given, discovers the nearest enclosing git root
///   from CWD while automatically refusing `$HOME` and filesystem roots (never
///   silently anchoring to `$HOME`).
pub fn resolve_project_root(
    explicit: Option<&Path>,
    allow_home_root: bool,
) -> Result<Option<PathBuf>, String> {
    if let Some(raw) = explicit {
        let sanitized =
            root::validate_root_path(raw, allow_home_root).map_err(|e| e.to_string())?;
        return match root::discover_git_root(&sanitized, allow_home_root) {
            Ok(git_root) => Ok(Some(git_root)),
            Err(RootError::NotGitRepo(_)) => {
                let resolved = util::soft_resolve(&sanitized);
                root::validate_root_path(&resolved, allow_home_root).map_err(|e| e.to_string())?;
                Ok(Some(resolved))
            }
            Err(err) => Err(err.to_string()),
        };
    }
    let cwd = std::env::current_dir()
        .map_err(|e| format!("cannot determine current working directory: {e}"))?;
    match root::discover_git_root(&cwd, allow_home_root) {
        Ok(git_root) => Ok(Some(git_root)),
        Err(RootError::NotGitRepo(_)) => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

/// Returns true if `tool_schema` explicitly declares property `key`.
fn schema_has_prop(tool_schema: Option<&Value>, key: &str) -> bool {
    tool_schema
        .and_then(|s| s.get("parameters"))
        .and_then(|p| p.get("properties"))
        .and_then(Value::as_object)
        .is_some_and(|props| props.iter().any(|(name, _)| name == key))
}

/// Extracts optional shared standalone parameters (`project_root`,
/// `allow_home_root`, `verbose`, `max_bytes`) from an MCP arguments object.
///
/// Keys not explicitly declared in `tool_schema` are stripped from the returned
/// arguments object so strict `additionalProperties: false` validators continue
/// enforcing every tool's exact contract.
pub fn extract_call_meta(
    tool: &str,
    tool_schema: Option<&Value>,
    args: &Value,
) -> Result<(CallMeta, Value), String> {
    let Value::Object(pairs) = args else {
        return Ok((CallMeta::default(), args.clone()));
    };
    let mut meta = CallMeta::default();
    let mut raw_root: Option<String> = None;
    let mut cleaned: Vec<(String, Value)> = Vec::with_capacity(pairs.len());

    for (key, value) in pairs {
        match key.as_str() {
            "allow_home_root" => {
                match value {
                    Value::Bool(flag) => meta.allow_home_root = *flag,
                    Value::Null => {}
                    other => {
                        return Err(format!(
                            "Input validation error: {tool}: allow_home_root must be a boolean (got {})",
                            other.py_type_name()
                        ));
                    }
                }
                if schema_has_prop(tool_schema, "allow_home_root") {
                    cleaned.push((key.clone(), value.clone()));
                }
            }
            "project_root" => {
                match value {
                    Value::String(text) if !text.trim().is_empty() => {
                        raw_root = Some(text.clone());
                    }
                    Value::Null => {}
                    Value::String(_) => {
                        return Err(format!(
                            "Input validation error: {tool}: project_root must be a non-empty string path"
                        ));
                    }
                    other => {
                        return Err(format!(
                            "Input validation error: {tool}: project_root must be a string path (got {})",
                            other.py_type_name()
                        ));
                    }
                }
                if schema_has_prop(tool_schema, "project_root") {
                    cleaned.push((key.clone(), value.clone()));
                }
            }
            "verbose" => {
                match value {
                    Value::Bool(flag) => meta.verbose = *flag,
                    Value::Null => {}
                    other => {
                        return Err(format!(
                            "Input validation error: {tool}: verbose must be a boolean (got {})",
                            other.py_type_name()
                        ));
                    }
                }
                if schema_has_prop(tool_schema, "verbose") {
                    cleaned.push((key.clone(), value.clone()));
                }
            }
            "max_bytes" => {
                match value {
                    Value::Int(n) if *n >= MIN_COMPACT_MAX_BYTES as i64 => {
                        meta.max_bytes = *n as usize;
                    }
                    Value::Null => {}
                    other => {
                        return Err(format!(
                            "Input validation error: {tool}: max_bytes must be an integer >= {MIN_COMPACT_MAX_BYTES} (got {})",
                            json::py_repr(other)
                        ));
                    }
                }
                if schema_has_prop(tool_schema, "max_bytes") {
                    cleaned.push((key.clone(), value.clone()));
                }
            }
            _ => cleaned.push((key.clone(), value.clone())),
        }
    }

    if let Some(raw) = raw_root {
        meta.project_root = resolve_project_root(Some(Path::new(&raw)), meta.allow_home_root)?;
    }

    Ok((meta, Value::Object(cleaned)))
}

/// Rejects empty paths, control characters (`\0`/`\n`/`\r`), Windows device
/// namespace paths (`\\.\...`, non-drive/non-UNC `\\?\...`), reserved DOS
/// device names (`CON`, `PRN`, `AUX`, `NUL`, `CONIN$`, `CONOUT$`, `CLOCK$`,
/// `COM1`..`COM9`, `LPT1`..`LPT9`), and NTFS Alternate Data Streams (`:stream`).
pub fn reject_unsafe_file_path(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.contains('\n')
        || trimmed.contains('\r')
    {
        return Err(format!("invalid path {raw:?}"));
    }
    root::validate_root_path(Path::new(trimmed), true).map_err(|e| e.to_string())?;
    if root::has_ntfs_ads(Path::new(trimmed)) {
        return Err(format!(
            "unsafe path rejected: NTFS ADS not allowed: {raw:?}"
        ));
    }
    Ok(())
}

/// Reads up to `limit` bytes from a regular file after rejecting Windows
/// device paths and NTFS alternate data streams.
pub fn read_file_capped(path: &Path, limit: u64, what: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    reject_unsafe_file_path(&path.to_string_lossy())?;
    let meta = std::fs::metadata(path)
        .map_err(|err| format!("cannot read {what} {}: {err}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{what} {} is not a regular file", path.display()));
    }
    if meta.len() > limit {
        return Err(format!(
            "{what} {} is {} bytes; the limit is {limit} bytes",
            path.display(),
            meta.len()
        ));
    }
    let file = std::fs::File::open(path)
        .map_err(|err| format!("cannot open {what} {}: {err}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("cannot read {what} {}: {err}", path.display()))?;
    if bytes.len() as u64 > limit {
        return Err(format!(
            "{what} {} exceeds the limit of {limit} bytes",
            path.display()
        ));
    }
    Ok(bytes)
}

/// Returns true if `meta` is a symlink or a Windows NTFS reparse point
/// (such as a directory junction).
pub fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn char_eq_os(a: char, b: char) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        a.eq_ignore_ascii_case(&b)
    } else {
        a == b
    }
}

fn match_char_class(p: &[char], start: usize, ch: char) -> Option<(bool, usize)> {
    let mut i = start + 1;
    let negate = i < p.len() && matches!(p[i], '!' | '^');
    if negate {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    while i < p.len() {
        if p[i] == ']' && !first {
            return Some((if negate { !matched } else { matched }, i + 1));
        }
        first = false;
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            let (lo, hi, c) = if cfg!(any(windows, target_os = "macos")) {
                (
                    p[i].to_ascii_lowercase(),
                    p[i + 2].to_ascii_lowercase(),
                    ch.to_ascii_lowercase(),
                )
            } else {
                (p[i], p[i + 2], ch)
            };
            if lo <= c && c <= hi {
                matched = true;
            }
            i += 3;
        } else {
            if char_eq_os(p[i], ch) {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

fn glob_seg_matches(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0_usize, 0_usize);
    let (mut star_p, mut star_t) = (None, 0_usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if pi < p.len() && p[pi] == '[' {
            if let Some((ok, next_pi)) = match_char_class(&p, pi, t[ti]) {
                if ok {
                    pi = next_pi;
                    ti += 1;
                    continue;
                }
            } else if char_eq_os('[', t[ti]) {
                pi += 1;
                ti += 1;
                continue;
            }
            if let Some(sp) = star_p {
                pi = sp + 1;
                star_t += 1;
                ti = star_t;
            } else {
                return false;
            }
        } else if pi < p.len() && (p[pi] == '?' || char_eq_os(p[pi], t[ti])) {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Walks repo entries matching glob segments `segs` under `dir` and rejects any
/// matched symlink/junction whose canonical target escapes `canon_root`.
pub fn check_glob_symlink_escape(
    dir: &Path,
    canon_root: &Path,
    segs: &[&str],
    raw: &str,
    budget: &mut usize,
) -> Result<(), String> {
    if segs.is_empty() || *budget == 0 {
        return Ok(());
    }
    let seg = segs[0];
    if seg == "**" {
        check_glob_symlink_escape(dir, canon_root, &segs[1..], raw, budget)?;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let name = entry.file_name().to_string_lossy().into_owned();
        if seg != "**" && !glob_seg_matches(seg, &name) {
            continue;
        }
        let child = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&child) else {
            continue;
        };
        if is_symlink_or_reparse(&meta) {
            let inside = std::fs::canonicalize(&child)
                .map(|c| c.starts_with(canon_root))
                .unwrap_or(false);
            if !inside {
                return Err(format!(
                    "glob {raw:?} matches symlink/junction {} escaping project_root",
                    child.display()
                ));
            }
            continue;
        }
        if meta.is_dir() {
            let next_segs = if seg == "**" { segs } else { &segs[1..] };
            check_glob_symlink_escape(&child, canon_root, next_segs, raw, budget)?;
        }
    }
    Ok(())
}

/// Safely reads a UTF-8 text file after rejecting Windows device paths / ADS
/// and enforcing `limit`.
pub fn read_text_file_safe(raw: &str, limit: u64, what: &str) -> Result<String, String> {
    reject_unsafe_file_path(raw)?;
    let bytes = read_file_capped(Path::new(raw.trim()), limit, what)?;
    String::from_utf8(bytes).map_err(|_| format!("{what} {raw:?} does not contain valid UTF-8"))
}

/// Confines a caller-supplied path strictly within `project_root`, rejecting
/// Windows device paths, NTFS ADS, outside absolute paths, `..` traversal, and
/// symlinks escaping `project_root`.
pub fn confine_repo_path(project_root: Option<&Path>, raw: &str) -> Result<PathBuf, String> {
    reject_unsafe_file_path(raw)?;
    let trimmed = raw.trim();
    let p = Path::new(trimmed);
    let mut has_root_or_prefix = false;
    for comp in p.components() {
        match comp {
            std::path::Component::ParentDir => {
                return Err(format!("path {raw:?} escapes repository via '..'"));
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                has_root_or_prefix = true;
            }
            _ => {}
        }
    }
    let leading_sep = trimmed.starts_with('/') || trimmed.starts_with('\\');
    let Some(root) = project_root else {
        if p.is_absolute() || has_root_or_prefix || leading_sep {
            return Err(format!(
                "absolute or drive/root-relative path {raw:?} rejected without a confined project_root"
            ));
        }
        return Ok(p.to_path_buf());
    };
    if !p.is_absolute() && (has_root_or_prefix || leading_sep) {
        return Err(format!(
            "drive-relative or root-relative path {raw:?} escapes project_root {}",
            root.display()
        ));
    }
    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let candidate = if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    };
    if let Ok(canon_target) = std::fs::canonicalize(&candidate) {
        if !canon_target.starts_with(&canon_root) {
            return Err(format!(
                "path {raw:?} resolves outside project_root {}",
                root.display()
            ));
        }
        return Ok(canon_target);
    }
    if p.is_absolute() && !candidate.starts_with(root) && !candidate.starts_with(&canon_root) {
        return Err(format!(
            "absolute path {raw:?} is outside project_root {}",
            root.display()
        ));
    }
    let mut anc = candidate.parent();
    while let Some(dir) = anc {
        if let Ok(canon_dir) = std::fs::canonicalize(dir) {
            if !canon_dir.starts_with(&canon_root) {
                return Err(format!(
                    "path {raw:?} traverses outside project_root {}",
                    root.display()
                ));
            }
            break;
        }
        anc = dir.parent();
    }
    Ok(candidate)
}

/// Converts CoordinationHub's internal `json::Value` into `velum::json::JsonValue`.
pub fn to_velum_json(val: &Value) -> JsonValue {
    match val {
        Value::Null => JsonValue::Null,
        Value::Bool(b) => JsonValue::Bool(*b),
        Value::Int(n) => JsonValue::Int(*n),
        Value::Float(f) => JsonValue::Float(*f),
        Value::String(s) => JsonValue::Str(s.clone()),
        Value::Array(items) => JsonValue::Array(items.iter().map(to_velum_json).collect()),
        Value::Object(pairs) => JsonValue::Object(
            pairs
                .iter()
                .map(|(k, v)| (k.clone(), to_velum_json(v)))
                .collect(),
        ),
    }
}

/// Converts `velum::json::JsonValue` back into CoordinationHub's `json::Value`.
pub fn from_velum_json(val: &JsonValue) -> Value {
    match val {
        JsonValue::Null => Value::Null,
        JsonValue::Bool(b) => Value::Bool(*b),
        JsonValue::Int(n) => Value::Int(*n),
        JsonValue::Float(f) => Value::Float(*f),
        JsonValue::Str(s) => Value::String(s.clone()),
        JsonValue::Array(items) => Value::Array(items.iter().map(from_velum_json).collect()),
        JsonValue::Object(pairs) => Value::Object(
            pairs
                .iter()
                .map(|(k, v)| (k.clone(), from_velum_json(v)))
                .collect(),
        ),
    }
}

/// Shapes a tool reply JSON value to stay strictly within `max_bytes` when
/// `verbose == false`, attaching `truncated_count` and `verbose_hint` via
/// `velum::compact::shape_json_object`. Returns the value untouched when
/// `verbose == true` or already within budget.
pub fn shape_compact(value: Value, verbose: bool, max_bytes: usize) -> Value {
    if verbose || json::dumps_tight(&value).len() <= max_bytes {
        return value;
    }
    let cfg = CompactConfig::compact(max_bytes);
    let shaped = compact::shape_json_object(to_velum_json(&value), &cfg);
    from_velum_json(&shaped.value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_project_root_and_refuses_home_and_fs_root() {
        let home = util::home_dir();
        let err = resolve_project_root(Some(&home), false).unwrap_err();
        assert!(err.contains("refusing home directory"), "{err}");
        assert!(resolve_project_root(Some(&home), true).is_ok());

        let fs_root = if cfg!(windows) {
            PathBuf::from(r"C:\")
        } else {
            PathBuf::from("/")
        };
        let root_err = resolve_project_root(Some(&fs_root), false).unwrap_err();
        assert!(root_err.contains("refusing filesystem root"), "{root_err}");
    }

    #[test]
    fn shape_compact_bounds_payload_and_honors_verbose() {
        let items: Vec<Value> = (0..120)
            .map(|i| json::s(format!("entry-{i:04}-payload-body-content")))
            .collect();
        let big = json::obj(vec![("items", json::arr(items))]);
        assert!(json::dumps_tight(&big).len() > 2048);

        let compact = shape_compact(big.clone(), false, 1024);
        assert!(json::dumps_tight(&compact).len() <= 1024);
        assert!(compact.get("truncated_count").is_some());
        assert!(compact.get("verbose_hint").is_some());

        let full = shape_compact(big.clone(), true, 1024);
        assert_eq!(full, big);
    }
}
