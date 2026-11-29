//! Fail when the repository starts the old Python program or names its tag.
//!
//! Usage: cargo run --release --example check_no_legacy [-- ROOT]
//!
//! CoordinationHub is the Rust binary. The Python 0.8.0 program it replaced
//! is not part of this repository: nothing here may fetch it, install it,
//! start a Python interpreter for it, or compare against it. This walks
//! `.github/`, `src/`, `tests/`, `examples/` and `scripts/` under ROOT
//! (default: the current directory) and every Markdown guide at the top
//! level except the two history files (`CHANGELOG.md`, `LLM_Development.md`),
//! and reports each line that holds one of `NEEDLES` (a guide: one of the
//! tag and branch names). A file in `ALLOWED`
//! may hold the needles its entry names, because there they are part of
//! what the binary itself does. Prints `no legacy`, or one
//! `path:line: needle` per hit on stderr with exit 1.

use std::path::{Path, PathBuf};

/// What starting, installing or fetching the old program looks like; the
/// first two are its tag and branch names. Each is split so this file does
/// not name it itself.
pub const NEEDLES: &[&str] = &[
    concat!("pre-", "rust-"),
    concat!("python", "-legacy"),
    concat!("setup-", "python"),
    concat!("pip ", "install"),
    concat!("pip3 ", "install"),
    concat!("py", "test"),
    concat!("PYTHON", "PATH"),
    concat!("mcp", "=="),
    concat!("--", "python"),
    concat!("python ", "-"),
    concat!("python3", " -"),
    concat!("Command::new(\"py", "thon"),
];

/// Product uses, by path: the needle may appear there and why.
pub const ALLOWED: &[(&str, &str, &str)] = &[
    (
        "src/act_view.rs",
        concat!("pip ", "install"),
        "the YAML coordination-spec error the binary replies with names the extra to install",
    ),
    (
        "src/act_view.rs",
        concat!("py", "test"),
        "the project scan skips the test runner's cache folder",
    ),
];

const FOLDERS: &[&str] = &[".github", "src", "tests", "examples", "scripts"];

/// Top-level Markdown files that keep their old wording as history.
const HISTORY: &[&str] = &["CHANGELOG.md", "LLM_Development.md"];

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            walk(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// The files the check reads, as paths relative to `root` with `/`.
pub fn files(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for folder in FOLDERS {
        walk(&root.join(folder), &mut found);
    }
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_file() && name.ends_with(".md") && !HISTORY.contains(&name.as_str()) {
                found.push(path);
            }
        }
    }
    let mut rel: Vec<String> = found
        .iter()
        .filter_map(|path| path.strip_prefix(root).ok())
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .collect();
    rel.sort();
    rel
}

/// Every `path:line: needle` hit in `text`, read as the file `path`. A
/// top-level guide is held only to the tag and branch names: `MIGRATION.md`
/// may still say what users of the old program ran.
pub fn hits(path: &str, text: &str) -> Vec<String> {
    let guide = path.ends_with(".md") && !path.contains('/');
    let needles = if guide { &NEEDLES[..2] } else { NEEDLES };
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        for needle in needles {
            let allowed = ALLOWED
                .iter()
                .any(|(file, word, _)| *file == path && word == needle);
            if !allowed && line.contains(needle) {
                out.push(format!("{path}:{}: {needle}", n + 1));
            }
        }
    }
    out
}

/// Every hit under `root`.
pub fn problems(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for path in files(root) {
        if let Ok(text) = std::fs::read_to_string(root.join(&path)) {
            out.extend(hits(&path, &text));
        }
    }
    out
}

#[allow(dead_code)]
fn main() {
    let root = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let found = problems(&root);
    if found.is_empty() {
        println!("no legacy");
        return;
    }
    for hit in &found {
        eprintln!("{hit}");
    }
    eprintln!(
        "the old Python program is not part of this repository; remove these \
         (a product use goes in ALLOWED in examples/check_no_legacy.rs, with its reason)"
    );
    std::process::exit(1);
}
