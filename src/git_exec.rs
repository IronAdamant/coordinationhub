//! Trusted read-only `git` execution isolated from caller environment hijacking
//! (`GIT_CONFIG_COUNT` -> `core.fsmonitor`, `GIT_CONFIG_GLOBAL`, `GIT_DIR`,
//! `GIT_WORK_TREE`, `GIT_EXEC_PATH`, and spoofed `PATH` `git.cmd`/`.bat`).
//!
//! Resolves the OS `git` binary strictly from fixed system locations (never `PATH`),
//! strips every `GIT_*` variable case-insensitively, pins `PATH` to trusted OS
//! directories, disables system/global git configs, and prepends
//! `--no-optional-locks -c core.fsmonitor=false`.

use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Locate the trusted OS `git` binary strictly from fixed system locations (never `PATH`).
pub fn system_git() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let sys_dir = windows_system_dir()?;
        let drive = windows_drive_prefix(&sys_dir)?;
        let candidates = [
            format!(r"{drive}\Program Files\Git\cmd\git.exe"),
            format!(r"{drive}\Program Files\Git\mingw64\bin\git.exe"),
            format!(r"{drive}\Program Files\Git\bin\git.exe"),
            format!(r"{drive}\Program Files (x86)\Git\cmd\git.exe"),
            format!(r"{drive}\Program Files (x86)\Git\bin\git.exe"),
        ];
        candidates
            .into_iter()
            .map(PathBuf::from)
            .find(|cand| is_trusted_windows_git(cand))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        const CANDIDATES: &[&str] = &[
            "/usr/bin/git",
            "/bin/git",
            "/usr/local/bin/git",
            "/opt/homebrew/bin/git",
            "/run/current-system/sw/bin/git",
        ];
        for cand in CANDIDATES {
            let path = Path::new(cand);
            if let Ok(meta) = fs::metadata(path) {
                if meta.is_file()
                    && meta.uid() == 0
                    && (meta.mode() & 0o022) == 0
                    && (meta.mode() & 0o111) != 0
                {
                    return Some(path.to_path_buf());
                }
            }
        }
        None
    }
    #[cfg(not(any(windows, unix)))]
    {
        None
    }
}

/// Build a read-only `git --no-optional-locks -c core.fsmonitor=false -C <root>`
/// command using the trusted OS `git` binary with all `GIT_*` overrides scrubbed
/// case-insensitively, pure-Rust Windows `core.autocrlf` fallback when unset in
/// local `.git/config` (`C2-E2E-1`), and `PATH` pinned to trusted OS directories.
pub fn git_command(root: &Path) -> Option<Command> {
    let git = system_git()?;
    let mut cmd = Command::new(plain_path(&git));
    scrub_git_env(&mut cmd, &git);
    cmd.arg("--no-optional-locks")
        .args(["-c", "core.fsmonitor=false"]);
    #[cfg(windows)]
    if let Some(val) = resolve_windows_autocrlf(&git, root) {
        cmd.args(["-c", &format!("core.autocrlf={val}")]);
    }
    #[cfg(not(windows))]
    let _ = resolve_windows_autocrlf as fn(&Path, &Path) -> Option<&'static str>;
    cmd.arg("-C")
        .arg(plain_path(root))
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null_device())
        .stdin(Stdio::null());
    Some(cmd)
}

const MAX_GITCONFIG_BYTES: u64 = 256 * 1024;
const MAX_GITDIR_POINTER_BYTES: u64 = 8 * 1024;

fn is_reparse_or_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        is_symlink_or_reparse(meta)
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn read_regular_lossy_capped(path: &Path, max_bytes: u64) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if is_reparse_or_link(&meta) || !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    let mut buf = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(max_bytes + 1)
        .read_to_end(&mut buf)
        .ok()?;
    (buf.len() as u64 <= max_bytes).then(|| String::from_utf8_lossy(&buf).into_owned())
}

fn is_regular_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| !is_reparse_or_link(&m) && m.is_dir())
        .unwrap_or(false)
}

fn strip_gitconfig_comment(raw: &str) -> &str {
    let (mut in_q, mut esc) = (false, false);
    for (i, &b) in raw.as_bytes().iter().enumerate() {
        if esc {
            esc = false;
        } else if in_q && b == b'\\' {
            esc = true;
        } else if b == b'"' {
            in_q = !in_q;
        } else if !in_q && matches!(b, b'#' | b';') {
            return &raw[..i];
        }
    }
    raw
}

fn unquote_gitconfig_val(raw: &str) -> String {
    let (mut out, mut q, mut esc) = (String::with_capacity(raw.len()), false, false);
    for ch in raw.trim().chars() {
        if esc {
            out.push(match ch {
                'n' => '\n',
                't' => '\t',
                'b' => '\x08',
                other => other,
            });
            esc = false;
        } else if ch == '\\' && q {
            esc = true;
        } else if ch == '"' {
            q = !q;
        } else {
            out.push(ch);
        }
    }
    out.trim().to_string()
}

fn parse_git_section_val(text: &str, section: &str, key: &str) -> Option<String> {
    let body = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let (mut in_sec, mut val) = (false, None);
    for raw in body.lines() {
        let mut line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            if let Some((hdr, after)) = rest.split_once(']') {
                in_sec = hdr.trim().eq_ignore_ascii_case(section);
                line = after.trim();
            } else {
                in_sec = false;
                continue;
            }
        }
        if !in_sec {
            continue;
        }
        let clean = strip_gitconfig_comment(line).trim();
        if clean.is_empty() {
            continue;
        }
        if let Some((k, v_raw)) = clean.split_once('=') {
            if k.trim().eq_ignore_ascii_case(key) {
                val = Some(unquote_gitconfig_val(v_raw).to_ascii_lowercase());
            }
        } else if clean.eq_ignore_ascii_case(key) {
            val = Some("true".to_string());
        }
    }
    val
}

fn parse_worktree_config_ext(text: &str) -> Option<bool> {
    match parse_git_section_val(text, "extensions", "worktreeconfig")?.as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" | "" => Some(false),
        _ => None,
    }
}

/// Pure-Rust parser extracting safe `core.autocrlf` (`"true"` | `"false"` | `"input"`),
/// stripping leading UTF-8 BOM and supporting bare boolean `autocrlf` keys under `[core]`.
pub fn parse_git_config_autocrlf(text: &str) -> Option<&'static str> {
    match parse_git_section_val(text, "core", "autocrlf")?.as_str() {
        "true" | "yes" | "on" | "1" => Some("true"),
        "false" | "no" | "off" | "0" => Some("false"),
        "input" => Some("input"),
        _ => None,
    }
}

fn local_gitconfig_sets_autocrlf(root: &Path) -> bool {
    for dir in root.ancestors() {
        let dot_git = dir.join(".git");
        let Ok(meta) = fs::symlink_metadata(&dot_git) else {
            continue;
        };
        if is_reparse_or_link(&meta) {
            return false;
        }
        let (git_dir, common_dir) = if meta.is_dir() {
            (dot_git.clone(), dot_git)
        } else if meta.is_file() {
            let Some(text) = read_regular_lossy_capped(&dot_git, MAX_GITDIR_POINTER_BYTES) else {
                return false;
            };
            let body = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
            let Some(rest) = body.trim().strip_prefix("gitdir:") else {
                return false;
            };
            let raw = PathBuf::from(rest.trim());
            let gd = if raw.is_absolute() {
                raw
            } else {
                dir.join(raw)
            };
            if !is_regular_dir(&gd) {
                return false;
            }
            let cd =
                match read_regular_lossy_capped(&gd.join("commondir"), MAX_GITDIR_POINTER_BYTES) {
                    Some(rel) => {
                        let rb = rel.strip_prefix('\u{FEFF}').unwrap_or(&rel);
                        let p = PathBuf::from(rb.trim());
                        let joined = if p.is_absolute() { p } else { gd.join(p) };
                        if is_regular_dir(&joined) {
                            joined
                        } else {
                            gd.clone()
                        }
                    }
                    None => gd.clone(),
                };
            (gd, cd)
        } else {
            return false;
        };
        let common_cfg = read_regular_lossy_capped(&common_dir.join("config"), MAX_GITCONFIG_BYTES);
        if common_cfg
            .as_deref()
            .and_then(|t| parse_git_section_val(t, "core", "autocrlf"))
            .is_some()
        {
            return true;
        }
        let check_wt = match common_cfg.as_deref().and_then(parse_worktree_config_ext) {
            Some(enabled) => enabled,
            None => git_dir != common_dir,
        };
        if check_wt
            && read_regular_lossy_capped(&git_dir.join("config.worktree"), MAX_GITCONFIG_BYTES)
                .and_then(|t| parse_git_section_val(&t, "core", "autocrlf"))
                .is_some()
        {
            return true;
        }
        return false;
    }
    false
}

/// Pure-Rust Windows `core.autocrlf` lookup when `GIT_CONFIG_NOSYSTEM=1` is set:
/// respects repo-local `.git/config` (and main/linked worktree `config.worktree`
/// when `extensions.worktreeConfig = true`) before falling back to trusted
/// `<GitInstallDir>/etc/gitconfig`.
pub fn resolve_windows_autocrlf(git_bin: &Path, root: &Path) -> Option<&'static str> {
    if local_gitconfig_sets_autocrlf(root) {
        return None;
    }
    let bin_dir = git_bin.parent()?;
    for base in [bin_dir.parent(), bin_dir.parent().and_then(Path::parent)]
        .into_iter()
        .flatten()
        .filter(|a| a.parent().is_some())
    {
        let etc_dir = base.join("etc");
        if !is_regular_dir(&etc_dir) {
            continue;
        }
        if let Some(val) =
            read_regular_lossy_capped(&etc_dir.join("gitconfig"), MAX_GITCONFIG_BYTES)
                .and_then(|t| parse_git_config_autocrlf(&t))
        {
            return Some(val);
        }
    }
    None
}

/// Run a hardened read-only git command in `root`.
pub fn git_readonly(root: &Path, args: &[&str]) -> Option<Output> {
    git_command(root)?.args(args).output().ok()
}

fn scrub_git_env(cmd: &mut Command, git_bin: &Path) {
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().to_ascii_uppercase().starts_with("GIT_") {
            cmd.env_remove(&k);
        }
    }
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_NOSYSTEM",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_EXEC_PATH",
        "GIT_TEMPLATE_DIR",
        "GIT_NAMESPACE",
        "GIT_CEILING_DIRECTORIES",
        "GIT_DISCOVERY_ACROSS_FILESYSTEM",
        "GIT_SHALLOW_FILE",
        "GIT_GRAFT_FILE",
        "GIT_REPLACE_REF_BASE",
        "GIT_EXTERNAL_DIFF",
    ] {
        cmd.env_remove(var);
    }
    cmd.env("PATH", trusted_path(git_bin));
}

fn trusted_path(git_bin: &Path) -> OsString {
    #[cfg(windows)]
    {
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Some(parent) = git_bin.parent() {
            dirs.push(plain_path(parent));
        }
        if let Some(sys_dir) = windows_system_dir() {
            dirs.push(plain_path(&sys_dir));
        }
        std::env::join_paths(dirs).unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Some(parent) = git_bin.parent() {
            dirs.push(parent.to_path_buf());
        }
        dirs.push(PathBuf::from("/usr/bin"));
        dirs.push(PathBuf::from("/bin"));
        std::env::join_paths(dirs).unwrap_or_default()
    }
}

fn plain_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str() {
            if let Some(rest) = s.strip_prefix(r"\\?\").or_else(|| s.strip_prefix("//?/")) {
                if rest.len() >= 4
                    && rest[..3].eq_ignore_ascii_case("unc")
                    && matches!(rest.as_bytes()[3], b'\\' | b'/')
                {
                    return PathBuf::from(format!(r"\\{}", &rest[4..]));
                }
                let bytes = rest.as_bytes();
                if bytes.len() >= 3
                    && bytes[0].is_ascii_alphabetic()
                    && bytes[1] == b':'
                    && matches!(bytes[2], b'\\' | b'/')
                {
                    return PathBuf::from(rest);
                }
            }
        }
        path.to_path_buf()
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

const fn null_device() -> &'static str {
    #[cfg(windows)]
    {
        "NUL"
    }
    #[cfg(not(windows))]
    {
        "/dev/null"
    }
}

#[cfg(windows)]
fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(windows)]
fn is_trusted_windows_git(path: &Path) -> bool {
    let mut cur = PathBuf::new();
    for comp in path.components() {
        cur.push(comp.as_os_str());
        if matches!(
            comp,
            std::path::Component::Prefix(_) | std::path::Component::RootDir
        ) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&cur) else {
            return false;
        };
        if is_symlink_or_reparse(&meta) {
            return false;
        }
    }
    fs::symlink_metadata(path)
        .map(|m| !is_symlink_or_reparse(&m) && m.is_file())
        .unwrap_or(false)
}

#[cfg(windows)]
fn windows_drive_prefix(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some(format!("{}:", bytes[0] as char))
    } else {
        None
    }
}

#[cfg(windows)]
fn windows_system_dir() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemDirectoryW(lp_buffer: *mut u16, u_size: u32) -> u32;
    }

    let mut buf = vec![0u16; 260];
    // SAFETY: `buf` is a writable UTF-16 buffer of `buf.len()` code units.
    let mut len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) };
    if len == 0 {
        return None;
    }
    if (len as usize) >= buf.len() {
        buf.resize(len as usize + 1, 0);
        // SAFETY: `buf` is resized to the length required by Windows.
        len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) };
        if len == 0 || (len as usize) >= buf.len() {
            return None;
        }
    }
    Some(PathBuf::from(OsString::from_wide(&buf[..len as usize])))
}
