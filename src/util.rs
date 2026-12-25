//! Clock, paths, limits, and a process file lock. No crates.

use std::fs::File;
use std::io::Error;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn local_stamp(epoch: f64) -> String {
    let secs = epoch as i64;
    #[cfg(unix)]
    {
        #[repr(C)]
        struct Tm {
            tm_sec: i32,
            tm_min: i32,
            tm_hour: i32,
            tm_mday: i32,
            tm_mon: i32,
            tm_year: i32,
            tm_wday: i32,
            tm_yday: i32,
            tm_isdst: i32,
            tm_gmtoff: i64,
            tm_zone: *const i8,
        }
        unsafe extern "C" {
            fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
        }
        let mut tm = unsafe { std::mem::zeroed::<Tm>() };
        // NULL means the time could not be converted (out of range, or no
        // time zone data); `tm` is then undefined, so show UTC instead.
        if unsafe { localtime_r(&secs, &mut tm) }.is_null() {
            return utc_stamp(secs);
        }
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    }
    // Windows: kernel32 converts with the active time zone's rules for
    // that date, which is what the C runtime's localtime does. kernel32 is
    // linked on every Windows target; naming a C runtime here would mix
    // runtimes on the GNU target.
    #[cfg(windows)]
    {
        #[repr(C)]
        struct FileTime {
            low: u32,
            high: u32,
        }
        #[repr(C)]
        #[derive(Default)]
        struct SystemTimeParts {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }
        unsafe extern "system" {
            fn FileTimeToSystemTime(
                file_time: *const FileTime,
                system_time: *mut SystemTimeParts,
            ) -> i32;
            fn SystemTimeToTzSpecificLocalTime(
                zone: *const std::ffi::c_void,
                universal: *const SystemTimeParts,
                local: *mut SystemTimeParts,
            ) -> i32;
        }
        const EPOCH_DIFFERENCE_SECS: i64 = 11_644_473_600;
        let Some(ticks) =
            (secs.saturating_add(EPOCH_DIFFERENCE_SECS).max(0) as u64).checked_mul(10_000_000)
        else {
            return utc_stamp(secs);
        };
        let file_time = FileTime {
            low: ticks as u32,
            high: (ticks >> 32) as u32,
        };
        let mut universal = SystemTimeParts::default();
        let mut local = SystemTimeParts::default();
        unsafe {
            if FileTimeToSystemTime(&file_time, &mut universal) == 0 {
                return utc_stamp(secs);
            }
            if SystemTimeToTzSpecificLocalTime(std::ptr::null(), &universal, &mut local) == 0 {
                local = universal;
            }
        }
        let _ = (local.day_of_week, local.milliseconds);
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            local.year, local.month, local.day, local.hour, local.minute, local.second
        )
    }
}

/// `secs` since the Unix epoch as a UTC `YYYY-MM-DD HH:MM:SS` stamp, for
/// when the local conversion fails. Civil-from-days (H. Hinnant).
pub fn utc_stamp(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn pid() -> i64 {
    std::process::id() as i64
}

pub fn env_i64(name: &str, default: i64) -> i64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

pub fn env_f64(name: &str, default: f64) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(default)
}

pub fn truncate(text: Option<String>, max_chars: i64) -> Option<String> {
    let text = text?;
    let max_chars = max_chars.max(0) as usize;
    let count = text.chars().count();
    if count <= max_chars {
        return Some(text);
    }
    Some(text.chars().take(max_chars).collect())
}

pub fn detect_project_root(start: &Path) -> Option<PathBuf> {
    let mut path = if start.is_absolute() {
        start.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(start)
    };
    for _ in 0..256 {
        let git = path.join(".git");
        if git.is_dir() || git.is_file() {
            return Some(path);
        }
        if !path.pop() {
            break;
        }
    }
    None
}

/// True when two normalised paths name the same file. Windows and macOS
/// file systems ignore case (by default), so there the comparison folds
/// case, as scopes and globs already do; elsewhere it is exact. Use it for
/// every comparison of lock keys: a file not yet created keeps the case it
/// was given, so two spellings of one new file must meet the same lock.
pub fn same_path(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if cfg!(any(windows, target_os = "macos")) {
        a.chars()
            .flat_map(char::to_lowercase)
            .eq(b.chars().flat_map(char::to_lowercase))
    } else {
        false
    }
}

/// On Windows, the plain form of a path as the file system reads it: a
/// `\\?\C:\...` or `\\?\UNC\server\...` prefix (any case) becomes `C:\...`
/// or `\\server\...`, NTFS alternate data stream suffixes (`:stream`,
/// `::$DATA`) on non-drive segments are stripped, and trailing dots and
/// spaces go from each name (Windows drops them when it opens a file, so
/// `a.rs.` and `a.rs::$DATA` are `a.rs`). Elsewhere the path is returned
/// unchanged.
pub fn plain_path(path: &str) -> String {
    if !cfg!(windows) {
        return path.to_string();
    }
    let unified = path.replace('/', "\\");
    let body = if unified.as_bytes().get(..8).is_some_and(|prefix| {
        prefix.eq_ignore_ascii_case(br"\\?\unc\") || prefix.eq_ignore_ascii_case(br"\\.\unc\")
    }) {
        format!(r"\\{}", &unified[8..])
    } else if let Some(rest) = unified
        .strip_prefix(r"\\?\")
        .or_else(|| unified.strip_prefix(r"\\.\"))
        .filter(|rest| {
            let bytes = rest.as_bytes();
            bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
        })
    {
        rest.to_string()
    } else if unified.starts_with(r"\\?\") || unified.starts_with(r"\\.\") {
        return path.to_string();
    } else {
        path.to_string()
    };
    let mut out = String::with_capacity(body.len());
    let mut name = String::new();
    let mut first_segment = true;
    let flush = |name: &mut String, out: &mut String, is_first: &mut bool| {
        let bytes = name.as_bytes();
        let is_drive =
            *is_first && bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
        // Strip NTFS alternate data stream suffix (`:stream` or `::$DATA`),
        // preserving the leading drive prefix (`C:`) on the first segment.
        let base = if is_drive {
            match name[2..].find(':') {
                Some(idx) => &name[..2 + idx],
                None => name.as_str(),
            }
        } else {
            match name.find(':') {
                Some(idx) => &name[..idx],
                None => name.as_str(),
            }
        };
        let trimmed = base.trim_end_matches(['.', ' ']);
        if trimmed.is_empty() || base == "." || base == ".." {
            out.push_str(base);
        } else {
            out.push_str(trimmed);
        }
        *is_first = false;
        name.clear();
    };
    for ch in body.chars() {
        if ch == '\\' || ch == '/' {
            flush(&mut name, &mut out, &mut first_segment);
            out.push(ch);
        } else {
            name.push(ch);
        }
    }
    flush(&mut name, &mut out, &mut first_segment);
    out
}

pub fn normalize_path(path: &str, project_root: Option<&Path>) -> String {
    let plain = plain_path(path);
    let raw = Path::new(&plain);
    let root_resolved = project_root.map(soft_resolve);
    let candidate = match &root_resolved {
        Some(root) if is_relative_to_root(raw) => root.join(raw),
        _ => raw.to_path_buf(),
    };
    let resolved = soft_resolve(&candidate);
    if let Some(root) = &root_resolved {
        if let Ok(rel) = resolved.strip_prefix(root) {
            let text = rel.to_string_lossy().replace('\\', "/");
            if text.is_empty() {
                return ".".into();
            }
            return text;
        }
    }
    resolved.to_string_lossy().replace('\\', "/")
}

/// True when `path` has neither a leading root (`/`, `\`) nor a drive/UNC
/// prefix, so it should be anchored against `project_root` rather than process
/// CWD.
fn is_relative_to_root(path: &Path) -> bool {
    use std::path::Component;
    !matches!(
        path.components().next(),
        Some(Component::Prefix(_)) | Some(Component::RootDir)
    )
}

/// `pathlib.Path(path).resolve()` (non-strict `os.path.realpath`).
pub fn soft_resolve(path: &Path) -> PathBuf {
    realpath(path)
}

/// `str(Path(path).resolve())`: native separators, as Python prints it.
pub fn path_str(path: &Path) -> String {
    realpath(path).to_string_lossy().into_owned()
}

/// CPython's `ntpath.realpath(path, strict=False)`: normalise, make
/// absolute, resolve the longest existing ancestor through the file system,
/// join the rest, and drop the `\\?\` prefix Windows hands back.
#[cfg(windows)]
fn realpath(path: &Path) -> PathBuf {
    use std::path::Component;
    const VERBATIM: &str = r"\\?\";
    let had_prefix = path.as_os_str().to_string_lossy().starts_with(VERBATIM);
    let joined = if had_prefix || path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut head = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    head.components().next_back(),
                    Some(Component::RootDir) | Some(Component::Prefix(_)) | None
                ) {
                    head.pop();
                }
            }
            other => head.push(other.as_os_str()),
        }
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let resolved = loop {
        if let Ok(found) = std::fs::canonicalize(&head) {
            break found;
        }
        match (head.parent(), head.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                head = parent.to_path_buf();
            }
            _ => break head,
        }
    };
    let mut out = resolved;
    for name in tail.iter().rev() {
        out.push(name);
    }
    if had_prefix {
        return out;
    }
    let text = out.to_string_lossy().into_owned();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(VERBATIM) {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    out
}

/// CPython's `posixpath.realpath(path, strict=False)`: walk the components,
/// follow symbolic links, keep missing components as written, then
/// `abspath`.
#[cfg(not(windows))]
fn realpath(path: &Path) -> PathBuf {
    fn join(base: &str, name: &str) -> String {
        if name.starts_with('/') {
            name.to_string()
        } else if base.is_empty() || base.ends_with('/') {
            format!("{base}{name}")
        } else {
            format!("{base}/{name}")
        }
    }
    fn split(path: &str) -> (String, String) {
        let cut = path.rfind('/').map(|i| i + 1).unwrap_or(0);
        let (head, tail) = path.split_at(cut);
        let trimmed = head.trim_end_matches('/');
        let head = if !head.is_empty() && trimmed.is_empty() {
            head.to_string()
        } else {
            trimmed.to_string()
        };
        (head, tail.to_string())
    }
    fn walk(
        mut path: String,
        rest: &str,
        seen: &mut Vec<(String, Option<String>)>,
    ) -> (String, bool) {
        let mut rest = rest.to_string();
        if rest.starts_with('/') {
            rest = rest[1..].to_string();
            path = "/".into();
        }
        while !rest.is_empty() {
            let (name, remaining) = match rest.split_once('/') {
                Some((name, remaining)) => (name.to_string(), remaining.to_string()),
                None => (rest.clone(), String::new()),
            };
            rest = remaining;
            if name.is_empty() || name == "." {
                continue;
            }
            if name == ".." {
                if !path.is_empty() {
                    let (head, last) = split(&path);
                    path = head;
                    if last == ".." {
                        path = join(&join(&path, ".."), "..");
                    }
                } else {
                    path = "..".into();
                }
                continue;
            }
            let newpath = join(&path, &name);
            let is_link = std::fs::symlink_metadata(&newpath)
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(false);
            if !is_link {
                path = newpath;
                continue;
            }
            if let Some((_, known)) = seen.iter().find(|(key, _)| *key == newpath) {
                match known {
                    Some(found) => {
                        path = found.clone();
                        continue;
                    }
                    None => return (join(&newpath, &rest), false),
                }
            }
            seen.push((newpath.clone(), None));
            let target = match std::fs::read_link(&newpath) {
                Ok(target) => target.to_string_lossy().into_owned(),
                Err(_) => {
                    path = newpath;
                    continue;
                }
            };
            let (resolved, ok) = walk(path, &target, seen);
            if !ok {
                return (join(&resolved, &rest), false);
            }
            if let Some(slot) = seen.iter_mut().find(|(key, _)| *key == newpath) {
                slot.1 = Some(resolved.clone());
            }
            path = resolved;
        }
        (path, true)
    }
    let text = path.to_string_lossy().into_owned();
    let (resolved, _) = walk(String::new(), &text, &mut Vec::new());
    let absolute = if resolved.starts_with('/') {
        resolved
    } else {
        let cwd = std::env::current_dir()
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "/".into());
        join(&cwd, &resolved)
    };
    let norm = PathBuf::from(posix_normpath(&absolute));
    #[cfg(target_os = "macos")]
    {
        // On macOS APFS (case-insensitive by default), canonicalize the longest
        // existing ancestor so paths resolve to true on-disk casing (matching
        // Windows `realpath` behavior) in addition to following symlinks.
        let mut head = norm.clone();
        let mut tail: Vec<std::ffi::OsString> = Vec::new();
        loop {
            if let Ok(found) = std::fs::canonicalize(&head) {
                let mut out = found;
                for name in tail.iter().rev() {
                    out.push(name);
                }
                return out;
            }
            match (head.parent(), head.file_name()) {
                (Some(parent), Some(name)) => {
                    tail.push(name.to_os_string());
                    head = parent.to_path_buf();
                }
                _ => return norm,
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    norm
}

/// `posixpath.normpath`.
#[cfg(not(windows))]
fn posix_normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let initial = if path.starts_with("//") && !path.starts_with("///") {
        2
    } else if path.starts_with('/') {
        1
    } else {
        0
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part != ".." || (initial == 0 && parts.is_empty()) || parts.last() == Some(&"..") {
            parts.push(part);
        } else if !parts.is_empty() {
            parts.pop();
        }
    }
    let body = parts.join("/");
    let out = format!("{}{body}", "/".repeat(initial));
    if out.is_empty() {
        ".".into()
    } else {
        out
    }
}

pub struct FileLock {
    file: File,
}

impl FileLock {
    pub fn exclusive(path: &Path) -> Result<Self, Error> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        // Poll a non-blocking lock instead of blocking in the kernel, so a
        // process that never lets go cannot hang this one: after
        // `lock_wait_s()` the call fails with `TimedOut`.
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs_f64(lock_wait_s());
        let mut pause = std::time::Duration::from_micros(200);
        loop {
            match try_lock_exclusive(&file) {
                Ok(true) => return Ok(Self { file }),
                Ok(false) => {}
                Err(err) => return Err(err),
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return Err(Error::new(
                    std::io::ErrorKind::TimedOut,
                    "store lock wait timed out",
                ));
            }
            std::thread::sleep(pause.min(deadline - now));
            pause = (pause * 2).min(std::time::Duration::from_millis(20));
        }
    }
}

/// Maximum lock-wait ceiling (1 hour) so extreme env values never panic
/// `Duration::from_secs_f64` or stall indefinitely.
const MAX_LOCK_WAIT_S: f64 = 3600.0;

/// How long a call waits for the store's file lock before giving up: 30 s,
/// or `COORDINATIONHUB_LOCK_WAIT_S` (finite, positive, clamped to 3600 s).
pub fn lock_wait_s() -> f64 {
    let wait = env_f64("COORDINATIONHUB_LOCK_WAIT_S", 30.0);
    if wait.is_finite() && wait > 0.0 {
        wait.min(MAX_LOCK_WAIT_S)
    } else {
        30.0
    }
}

impl FileLock {
    /// The lock file's length in bytes. The journal counts its compactions
    /// here (one byte each, see `db::Store::compact`): the lock file is
    /// open on every call anyway and is never read for its content, so
    /// this is the cheapest exact signal that the journal was replaced.
    pub fn size(&self) -> u64 {
        self.file.metadata().map(|meta| meta.len()).unwrap_or(0)
    }

    /// Makes the lock file one byte longer. Only the holder calls this.
    pub fn grow(&mut self) -> Result<(), Error> {
        use std::io::{Seek, SeekFrom, Write};
        self.file.seek(SeekFrom::End(0))?;
        self.file.write_all(b"c")?;
        self.file.flush()
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = unlock(&self.file);
    }
}

/// Ok(true) when the lock was taken, Ok(false) when another holder has it.
#[cfg(unix)]
fn try_lock_exclusive(file: &File) -> Result<bool, Error> {
    use std::os::unix::io::AsRawFd;
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
    if rc == 0 {
        return Ok(true);
    }
    let err = Error::last_os_error();
    match err.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted => Ok(false),
        _ => Err(err),
    }
}

#[cfg(unix)]
fn unlock(file: &File) -> Result<(), Error> {
    use std::os::unix::io::AsRawFd;
    const LOCK_UN: i32 = 8;
    let rc = unsafe { flock(file.as_raw_fd(), LOCK_UN) };
    if rc == 0 {
        Ok(())
    } else {
        Err(Error::last_os_error())
    }
}

#[cfg(unix)]
unsafe extern "C" {
    fn flock(fd: i32, op: i32) -> i32;
}

/// Windows `OVERLAPPED`: LockFileEx reads the lock offset from it.
#[cfg(windows)]
#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    event: *mut std::ffi::c_void,
}

/// Ok(true) when the lock was taken, Ok(false) when another holder has it.
#[cfg(windows)]
fn try_lock_exclusive(file: &File) -> Result<bool, Error> {
    use std::os::windows::io::AsRawHandle;
    const LOCKFILE_FAIL_IMMEDIATELY: u32 = 1;
    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 2;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    let mut overlapped = Overlapped {
        internal: 0,
        internal_high: 0,
        offset: 0,
        offset_high: 0,
        event: std::ptr::null_mut(),
    };
    // SAFETY: the handle is open for the life of `file`, and `overlapped`
    // is a valid OVERLAPPED that outlives this synchronous call.
    let rc = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut overlapped as *mut Overlapped as *mut std::ffi::c_void,
        )
    };
    if rc != 0 {
        return Ok(true);
    }
    let err = Error::last_os_error();
    if err.raw_os_error() == Some(ERROR_LOCK_VIOLATION) {
        Ok(false)
    } else {
        Err(err)
    }
}

#[cfg(windows)]
fn unlock(file: &File) -> Result<(), Error> {
    use std::os::windows::io::AsRawHandle;
    let rc = unsafe { UnlockFile(file.as_raw_handle(), 0, 0, 1, 0) };
    if rc == 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(windows)]
unsafe extern "system" {
    fn LockFileEx(
        file: *mut std::ffi::c_void,
        flags: u32,
        reserved: u32,
        low: u32,
        high: u32,
        overlapped: *mut std::ffi::c_void,
    ) -> i32;
    fn UnlockFile(
        file: *mut std::ffi::c_void,
        low: u32,
        high: u32,
        len_low: u32,
        len_high: u32,
    ) -> i32;
}

/// Row count for a `limit` argument. A negative limit has no upper bound,
/// as it had in 0.8.0, which passed it to SQLite's `LIMIT ?`.
pub fn sql_limit(limit: i64) -> usize {
    if limit < 0 {
        usize::MAX
    } else {
        limit as usize
    }
}

/// `pathlib.Path.home()`: USERPROFILE on Windows, HOME elsewhere.
pub fn home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            return PathBuf::from(profile);
        }
        let drive = std::env::var("HOMEDRIVE").unwrap_or_default();
        let path = std::env::var("HOMEPATH").unwrap_or_default();
        PathBuf::from(format!("{drive}{path}"))
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
    }
}
