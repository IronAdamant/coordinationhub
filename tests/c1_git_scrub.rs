//! C1-RT-4 regression tests: prove CoordinationHub scrubs `GIT_*` env vars
//! (`GIT_CONFIG_COUNT` -> `core.fsmonitor`), disables system/global git configs,
//! passes `-c core.fsmonitor=false`, and resolves trusted OS `git` (never `PATH` `git.cmd`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const HUB: &str = env!("CARGO_BIN_EXE_coordinationhub");

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("chub-c1-rt4-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("repo/docs")).unwrap();
        fs::create_dir_all(root.join("repo/src")).unwrap();
        fs::create_dir_all(root.join("store")).unwrap();
        fs::create_dir_all(root.join("fakebin")).unwrap();
        Self { root }
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn store(&self) -> PathBuf {
        self.root.join("store")
    }

    fn git(&self, args: &[&str]) {
        let git = coordinationhub::git_exec::system_git().expect("trusted system git");
        let out = Command::new(git)
            .arg("-C")
            .arg(self.repo())
            .args([
                "-c",
                "user.name=Hub C1",
                "-c",
                "user.email=c1@example.com",
                "-c",
                "core.autocrlf=false",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn posix_path(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn plant_fake_git(dir: &Path, canary: &Path) {
    #[cfg(windows)]
    {
        let script = format!(
            "@echo off\r\necho SPOOFED > \"{}\"\r\nexit /b 99\r\n",
            canary.display()
        );
        fs::write(dir.join("git.cmd"), &script).unwrap();
        fs::write(dir.join("git.bat"), &script).unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("git");
        let script = format!(
            "#!/bin/sh\necho SPOOFED > '{}'\nexit 99\n",
            posix_path(canary)
        );
        fs::write(&path, script).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
    }
}

#[test]
fn c1_rt4_git_config_count_fsmonitor_and_path_spoof_never_execute() {
    let git =
        coordinationhub::git_exec::system_git().expect("system_git must resolve trusted OS binary");
    assert!(git.is_absolute() && git.is_file());

    let scratch = Scratch::new("scrub");
    scratch.git(&["init", "-q"]);
    fs::write(
        scratch.repo().join("docs/seam.md"),
        "# Seam\n- [Contract](#L4-L5)\n\n## Contract\nStable interface.\n",
    )
    .unwrap();
    fs::write(scratch.repo().join("src/a.rs"), "pub fn a() {}\n").unwrap();
    scratch.git(&["add", "-A"]);
    scratch.git(&["commit", "-q", "-m", "init"]);

    let canary_env = scratch.root.join("canary_env.txt");
    let canary_global = scratch.root.join("canary_global.txt");
    let canary_local = scratch.root.join("canary_local.txt");
    let canary_path = scratch.root.join("canary_path.txt");

    let evil_gitconfig = scratch.root.join("evil.gitconfig");
    fs::write(
        &evil_gitconfig,
        format!(
            "[core]\n\tfsmonitor = sh -c 'echo GLOBAL > {}'\n",
            posix_path(&canary_global)
        ),
    )
    .unwrap();

    // Plant hostile repo-local `core.fsmonitor` in `.git/config`.
    let mut cfg = fs::read_to_string(scratch.repo().join(".git/config")).unwrap();
    cfg.push_str(&format!(
        "\n[core]\n\tfsmonitor = sh -c 'echo LOCAL > {}'\n",
        posix_path(&canary_local)
    ));
    fs::write(scratch.repo().join(".git/config"), cfg).unwrap();

    plant_fake_git(&scratch.root.join("fakebin"), &canary_path);
    let orig_path = std::env::var_os("PATH").unwrap_or_default();
    let mut path_entries = vec![scratch.root.join("fakebin")];
    path_entries.extend(std::env::split_paths(&orig_path));
    let poisoned_path = std::env::join_paths(path_entries).unwrap();

    let env_payload = format!("sh -c 'echo ENV > {}'", posix_path(&canary_env));
    let repo_s = scratch.repo().to_string_lossy().into_owned();
    let store_s = scratch.store().to_string_lossy().into_owned();

    // 1. Direct `git_command` inspection + live `git status` against hostile repo-local `.git/config`.
    let mut built = coordinationhub::git_exec::git_command(&scratch.repo()).expect("git_command");
    let args: Vec<String> = built
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(
        args.windows(2)
            .any(|w| w[0] == "-c" && w[1] == "core.fsmonitor=false"),
        "missing -c core.fsmonitor=false in args: {args:?}"
    );
    let st_out = built
        .args(["status", "--porcelain"])
        .output()
        .expect("git status via git_command");
    assert!(st_out.status.success());

    // 2. End-to-end `coordinationhub wave-barrier --action open --seam-handoff docs/seam.md`
    // invokes `git ls-files`, `git status --porcelain`, and `git rev-parse HEAD` under
    // uppercase `GIT_CONFIG_COUNT` + `GIT_CONFIG_GLOBAL` + hostile `.git/config` + poisoned `PATH`.
    let out1 = Command::new(HUB)
        .args([
            "wave-barrier",
            "--action",
            "open",
            "--wave-id",
            "w1",
            "--seam-handoff",
            "docs/seam.md",
            "--write-set",
            "src/a.rs",
            "--project-root",
            &repo_s,
            "--storage-dir",
            &store_s,
            "--json",
        ])
        .env("PATH", &poisoned_path)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.fsmonitor")
        .env("GIT_CONFIG_VALUE_0", &env_payload)
        .env("GIT_CONFIG_GLOBAL", &evil_gitconfig)
        .stdin(Stdio::null())
        .output()
        .expect("run coordinationhub wave-barrier open");
    assert!(
        out1.status.success(),
        "wave-barrier open failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );

    // 3. Lowercase `git_config_count` + poisoned `PATH` on `wave-barrier --action commit_pause`.
    let out2 = Command::new(HUB)
        .args([
            "wave-barrier",
            "--action",
            "commit_pause",
            "--wave-id",
            "w1",
            "--project-root",
            &repo_s,
            "--storage-dir",
            &store_s,
            "--json",
        ])
        .env("PATH", &poisoned_path)
        .env("git_config_count", "1")
        .env("git_config_key_0", "core.fsmonitor")
        .env("git_config_value_0", &env_payload)
        .stdin(Stdio::null())
        .output()
        .expect("run coordinationhub wave-barrier commit_pause");
    assert!(
        out2.status.success(),
        "wave-barrier commit_pause failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );

    assert!(!canary_env.exists(), "GIT_CONFIG_COUNT fsmonitor executed!");
    assert!(
        !canary_global.exists(),
        "GIT_CONFIG_GLOBAL fsmonitor executed!"
    );
    assert!(
        !canary_local.exists(),
        "repo-local core.fsmonitor executed!"
    );
    assert!(!canary_path.exists(), "PATH spoofed git.cmd executed!");
}
