//! Idea 1.11: Closed-World Seam Waves (`prod_writer != test_writer`, upstream
//! wave committed & self-indexed H2 `#L<start>-L<end>` seam handoff checks)
//! and atomic `check_scope_expansion(wave_id, paths)`.

use crate::db::State;
use crate::json::{self, Value};
use crate::util;
use crate::wave_barrier::{git_readonly, is_commit_sha, load_waves, WavePhase};
use std::path::Path;

pub use crate::scope_expansion::check_scope_expansion;

/// Returns true if any path segment in `raw` is `..` (parent traversal).
pub fn has_parent_traversal(raw: &str) -> bool {
    raw.split(['/', '\\']).any(|seg| seg == "..")
}

/// Normalizes a path or glob before role classification (`is_test_path` /
/// `is_doc_only_path`), collapsing `.` / `..` segments and anchoring relative
/// globs against `project_root` when present.
pub fn normalize_scope_glob(raw: &str, project_root: Option<&Path>) -> String {
    if let Some(root) = project_root {
        return util::normalize_path(raw, Some(root));
    }
    let plain = util::plain_path(raw).replace('\\', "/");
    let abs = plain.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for seg in plain.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if stack.last().is_some_and(|s| *s != "..") {
                stack.pop();
            } else if !abs {
                stack.push("..");
            }
        } else {
            stack.push(seg);
        }
    }
    let joined = stack.join("/");
    if abs {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".into()
    } else {
        joined
    }
}

/// Returns true if a normalized path or glob targets test code.
pub fn is_test_path(path: &str) -> bool {
    let low = path.replace('\\', "/").to_ascii_lowercase();
    let trimmed = low.trim_start_matches("./").trim_start_matches('/');
    if trimmed.starts_with("tests/")
        || trimmed == "tests"
        || trimmed.starts_with("test/")
        || trimmed == "test"
        || trimmed.starts_with("__tests__/")
        || trimmed.contains("/tests/")
        || trimmed.contains("/test/")
        || trimmed.contains("/__tests__/")
    {
        return true;
    }
    let file = trimmed.rsplit('/').next().unwrap_or(trimmed);
    file.starts_with("test_")
        || file.contains("_test.")
        || file.contains("_tests.")
        || file.contains(".test.")
        || file.contains(".spec.")
        || file.ends_with("_test")
        || file.ends_with("_tests")
}

fn exact_scope_segs(norm: &str) -> Vec<String> {
    let low = norm.replace('\\', "/").to_ascii_lowercase();
    let trimmed = low.trim_start_matches("./").trim_start_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return vec!["**".into()];
    }
    let trailing_slash = trimmed.ends_with('/');
    let mut segs: Vec<String> = trimmed
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .map(str::to_string)
        .collect();
    if segs.is_empty() {
        return vec!["**".into()];
    }
    let last = segs.last().map(String::as_str).unwrap_or("");
    let looks_like_dir =
        trailing_slash || (!last.contains('.') && !last.contains('*') && !last.contains('?'));
    if looks_like_dir && last != "**" {
        segs.push("**".into());
    }
    segs
}

fn exact_glob_overlap(norm: &str, pattern: &[&str]) -> bool {
    let owned = exact_scope_segs(norm);
    let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
    crate::act_lock::path_patterns_overlap(&refs, pattern)
}

fn is_broad_root_code_glob(norm: &str) -> bool {
    let segs = exact_scope_segs(norm);
    if segs.len() == 1 && (segs[0] == "**" || segs[0] == "*") {
        return true;
    }
    segs.len() == 2
        && segs[1] == "**"
        && matches!(
            segs[0].as_str(),
            "src" | "crates" | "packages" | "pkg" | "lib" | "app" | "cmd" | "internal" | "modules"
        )
}

fn glob_overlaps_test_scope(norm: &str, include_colocated: bool) -> bool {
    if is_test_path(norm) {
        return true;
    }
    if is_doc_only_path(norm) {
        return false;
    }
    const ROOT_TESTS: &[&[&str]] = &[&["tests", "**"], &["test", "**"], &["__tests__", "**"]];
    if ROOT_TESTS.iter().any(|p| exact_glob_overlap(norm, p)) {
        return true;
    }
    if !include_colocated {
        return false;
    }
    const COLOCATED_TESTS: &[&[&str]] = &[
        &["**", "tests", "**"],
        &["**", "test", "**"],
        &["**", "__tests__", "**"],
        &["**", "*_test.*"],
        &["**", "*_tests.*"],
        &["**", "*.test.*"],
        &["**", "*.spec.*"],
        &["**", "test_*"],
    ];
    COLOCATED_TESTS.iter().any(|p| exact_glob_overlap(norm, p))
}

fn glob_overlaps_prod_scope(norm: &str) -> bool {
    if !is_test_path(norm) && !is_doc_only_path(norm) {
        return true;
    }
    const PROD_PROBES: &[&[&str]] = &[
        &["src", "lib.rs"],
        &["src", "auth.rs"],
        &["crates", "core", "src", "lib.rs"],
        &["pkg", "service.go"],
        &["app", "index.ts"],
        &["lib", "main.py"],
        &["main.rs"],
    ];
    PROD_PROBES.iter().any(|p| exact_glob_overlap(norm, p))
}

fn is_doc_only_path(path: &str) -> bool {
    let low = path.replace('\\', "/").to_ascii_lowercase();
    let trimmed = low.trim_start_matches("./").trim_start_matches('/');
    trimmed.starts_with("docs/")
        || trimmed == "docs"
        || trimmed.ends_with(".md")
        || trimmed.ends_with(".txt")
        || trimmed.starts_with(".swarmwork/")
}

/// Checks `prod_writer != test_writer` pairwise separation across wave members.
pub fn check_prod_test_separation(members: &[(String, Option<String>, Vec<String>)]) -> Vec<Value> {
    check_prod_test_separation_in_root(members, None)
}

/// Checks `prod_writer != test_writer` separation after rejecting `..` parent
/// traversals and normalizing every scope glob relative to `project_root`.
pub fn check_prod_test_separation_in_root(
    members: &[(String, Option<String>, Vec<String>)],
    project_root: Option<&Path>,
) -> Vec<Value> {
    let mut violations = Vec::new();
    for (agent_id, role, scope) in members {
        let mut prod_paths = Vec::new();
        let mut test_paths = Vec::new();
        let mut traversal_paths = Vec::new();
        for glob in scope {
            if has_parent_traversal(glob) {
                traversal_paths.push(glob.clone());
            }
            let norm = normalize_scope_glob(glob, project_root);
            let include_colocated =
                role.as_deref() == Some("prod_writer") || is_broad_root_code_glob(&norm);
            let hits_test = glob_overlaps_test_scope(&norm, include_colocated);
            let hits_prod = glob_overlaps_prod_scope(&norm);
            if hits_test {
                test_paths.push(glob.clone());
            }
            if hits_prod {
                prod_paths.push(glob.clone());
            }
        }
        if !traversal_paths.is_empty() {
            violations.push(json::obj(vec![
                ("kind", json::s("scope_parent_traversal")),
                ("agent_id", json::s(agent_id)),
                ("offending_paths", json::string_list(&traversal_paths)),
                (
                    "message",
                    json::s(format!(
                        "agent {agent_id:?} scope {traversal_paths:?} contains '..' parent traversal (forbidden)"
                    )),
                ),
            ]));
        }
        match role.as_deref() {
            Some("prod_writer") if !test_paths.is_empty() => violations.push(json::obj(vec![
                ("kind", json::s("prod_writer_in_test_scope")),
                ("agent_id", json::s(agent_id)),
                ("role", json::s("prod_writer")),
                ("offending_paths", json::string_list(&test_paths)),
                (
                    "message",
                    json::s(format!(
                        "prod_writer {agent_id:?} cannot own test paths {test_paths:?} (prod_writer != test_writer)"
                    )),
                ),
            ])),
            Some("test_writer") if !prod_paths.is_empty() => violations.push(json::obj(vec![
                ("kind", json::s("test_writer_in_prod_scope")),
                ("agent_id", json::s(agent_id)),
                ("role", json::s("test_writer")),
                ("offending_paths", json::string_list(&prod_paths)),
                (
                    "message",
                    json::s(format!(
                        "test_writer {agent_id:?} cannot own production paths {prod_paths:?} (prod_writer != test_writer)"
                    )),
                ),
            ])),
            _ if !prod_paths.is_empty() && !test_paths.is_empty() => {
                violations.push(json::obj(vec![
                    ("kind", json::s("mixed_prod_and_test_writer")),
                    ("agent_id", json::s(agent_id)),
                    ("prod_paths", json::string_list(&prod_paths)),
                    ("test_paths", json::string_list(&test_paths)),
                    (
                        "message",
                        json::s(format!(
                            "agent {agent_id:?} mixes production and test paths; prod_writer != test_writer requires separate agents"
                        )),
                    ),
                ]));
            }
            _ => {}
        }
    }
    violations
}

/// Verifies top-of-file H2 `#L<start>-L<end>` index spans inside a seam handoff
/// markdown file and optionally verifies git tracking and cleanliness.
pub fn verify_seam_handoff(
    seam_path: &str,
    project_root: Option<&Path>,
    require_committed: bool,
) -> Vec<Value> {
    let mut issues = Vec::new();
    let full = match crate::root_guard::confine_repo_path(project_root, seam_path) {
        Ok(p) => p,
        Err(err) => {
            issues.push(json::obj(vec![
                ("kind", json::s("seam_handoff_outside_root")),
                ("path", json::s(seam_path)),
                ("message", json::s(err)),
            ]));
            return issues;
        }
    };
    let text = match std::fs::read_to_string(&full) {
        Ok(t) => t,
        Err(err) => {
            issues.push(json::obj(vec![
                ("kind", json::s("seam_handoff_missing")),
                ("path", json::s(seam_path)),
                (
                    "message",
                    json::s(format!(
                        "cannot read seam handoff {}: {err}",
                        full.display()
                    )),
                ),
            ]));
            return issues;
        }
    };
    let lines: Vec<&str> = text.lines().collect();
    let mut spans: Vec<(usize, usize, usize)> = Vec::new();
    for (idx, line) in lines.iter().enumerate().take(60) {
        let mut rest = *line;
        while let Some(pos) = rest.find("#L") {
            let after = &rest[pos + 2..];
            let s_len = after.bytes().take_while(u8::is_ascii_digit).count();
            if s_len > 0 && after[s_len..].starts_with("-L") {
                let tail = &after[s_len + 2..];
                let e_len = tail.bytes().take_while(u8::is_ascii_digit).count();
                if e_len > 0 {
                    if let (Ok(s), Ok(e)) = (
                        after[..s_len].parse::<usize>(),
                        tail[..e_len].parse::<usize>(),
                    ) {
                        spans.push((idx + 1, s, e));
                    }
                    rest = &tail[e_len..];
                    continue;
                }
            }
            rest = &after[1.min(after.len())..];
        }
    }
    if spans.is_empty() {
        issues.push(json::obj(vec![
            ("kind", json::s("seam_handoff_unindexed")),
            ("path", json::s(seam_path)),
            (
                "message",
                json::s("seam handoff lacks top-of-file H2 #L<start>-L<end> line-span index"),
            ),
        ]));
    } else {
        for (index_line, start, end) in spans {
            let valid = start >= 1
                && start <= end
                && end <= lines.len()
                && lines[start - 1].trim_start().starts_with("## ");
            if !valid {
                issues.push(json::obj(vec![
                    ("kind", json::s("seam_handoff_stale_index")),
                    ("path", json::s(seam_path)),
                    ("index_line", json::i(index_line as i64)),
                    ("span", json::s(format!("#L{start}-L{end}"))),
                    (
                        "message",
                        json::s(format!(
                            "index span #L{start}-L{end} (line {index_line}) does not match an H2 heading within 1..={}",
                            lines.len()
                        )),
                    ),
                ]));
            }
        }
    }
    if require_committed {
        if let Some(root) = project_root.filter(|r| crate::velum::root::has_git_marker(r)) {
            let norm = util::normalize_path(seam_path, Some(root));
            let tracked = git_readonly(root, &["ls-files", "--error-unmatch", "--", &norm])
                .map(|o| o.status.success())
                .unwrap_or(false);
            let status_out = git_readonly(root, &["status", "--porcelain", "--", &norm])
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default();
            if !tracked || !status_out.is_empty() {
                issues.push(json::obj(vec![
                    ("kind", json::s("seam_handoff_uncommitted")),
                    ("path", json::s(&norm)),
                    (
                        "message",
                        json::s(format!(
                            "seam handoff {norm:?} is untracked or uncommitted; commit Wave K-1 seam contract before launching Wave K"
                        )),
                    ),
                ]));
            }
        }
    }
    issues
}

/// Checks upstream-wave-committed prerequisites before launching Wave K.
pub fn check_upstream_prerequisites(
    state: &State,
    upstream_wave_id: Option<&str>,
    seam_handoff_path: Option<&str>,
    require_committed: bool,
    project_root: Option<&Path>,
) -> Vec<Value> {
    let mut issues = Vec::new();
    if let Some(up_id) = upstream_wave_id {
        let waves = load_waves(state);
        match waves.get(up_id) {
            None => issues.push(json::obj(vec![
                ("kind", json::s("upstream_wave_missing")),
                ("upstream_wave_id", json::s(up_id)),
                (
                    "message",
                    json::s(format!(
                        "upstream wave {up_id:?} is not recorded; commit Wave K-1 before launching Wave K"
                    )),
                ),
            ])),
            Some(up) => {
                let committed = matches!(up.state, WavePhase::HeadAdvanced | WavePhase::WaveClosed)
                    && up.commit_sha.as_deref().is_some_and(is_commit_sha);
                if !committed {
                    issues.push(json::obj(vec![
                        ("kind", json::s("upstream_wave_uncommitted")),
                        ("upstream_wave_id", json::s(up_id)),
                        ("upstream_state", json::s(up.state.as_str())),
                        (
                            "message",
                            json::s(format!(
                                "upstream wave {up_id:?} is in {} without a verified commit_sha",
                                up.state.as_str()
                            )),
                        ),
                    ]));
                }
            }
        }
    }
    if let Some(seam) = seam_handoff_path {
        issues.extend(verify_seam_handoff(seam, project_root, require_committed));
    }
    issues
}
