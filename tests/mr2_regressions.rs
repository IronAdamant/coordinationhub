//! Meta-Review #2 regression tests for `coordinationhub` (`MR2-S-15`).

use coordinationhub::git_exec::{git_command, parse_git_config_autocrlf, resolve_windows_autocrlf};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(tag: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "chub-mr2-{tag}-{}-{}-{n}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn mr2_s15_windows_autocrlf_bom_bare_boolean_and_main_worktree_config() {
    assert_eq!(
        parse_git_config_autocrlf("\u{FEFF}[core]\n\tautocrlf = false\n"),
        Some("false")
    );
    assert_eq!(
        parse_git_config_autocrlf("\u{FEFF}[core]\n\tautocrlf\n"),
        Some("true")
    );
    assert_eq!(
        parse_git_config_autocrlf("[core]\n\tautocrlf # comment = false\n"),
        Some("true")
    );
    assert_eq!(
        parse_git_config_autocrlf("[core]\n\tautocrlf = false\n\tautocrlf\n"),
        Some("true")
    );
    assert_eq!(
        parse_git_config_autocrlf("[core]\n\tautocrlf\n\tautocrlf = false\n"),
        Some("false")
    );
    assert_eq!(
        parse_git_config_autocrlf("[core \"sub\"]\n\tautocrlf\n"),
        None
    );

    let td = temp_dir("s15");
    let fake_git = td.join("FakeGit");
    let git_bin = fake_git.join("cmd/git.exe");
    fs::create_dir_all(git_bin.parent().unwrap()).unwrap();
    fs::create_dir_all(fake_git.join("etc")).unwrap();
    fs::write(&git_bin, b"").unwrap();
    fs::write(
        fake_git.join("etc/gitconfig"),
        "\u{FEFF}[core]\n\tautocrlf\n",
    )
    .unwrap();

    // BOM-prefixed system gitconfig with bare boolean `autocrlf` applies when local is unset.
    let r_plain = td.join("r_plain");
    fs::create_dir_all(r_plain.join(".git")).unwrap();
    fs::write(r_plain.join(".git/config"), "[core]\n\tbare = false\n").unwrap();
    assert_eq!(resolve_windows_autocrlf(&git_bin, &r_plain), Some("true"));

    // BOM-prefixed local `.git/config` and bare boolean local `autocrlf` suppress system fallback.
    let r_bom = td.join("r_bom");
    fs::create_dir_all(r_bom.join(".git")).unwrap();
    fs::write(
        r_bom.join(".git/config"),
        "\u{FEFF}[core]\n\tautocrlf = false\n",
    )
    .unwrap();
    assert_eq!(resolve_windows_autocrlf(&git_bin, &r_bom), None);

    let r_bare = td.join("r_bare");
    fs::create_dir_all(r_bare.join(".git")).unwrap();
    fs::write(r_bare.join(".git/config"), "[core]\n\tautocrlf\n").unwrap();
    assert_eq!(resolve_windows_autocrlf(&git_bin, &r_bare), None);

    // Main-worktree `.git/config.worktree` respected iff `extensions.worktreeConfig` is enabled.
    let r_wt = td.join("r_main_wt");
    fs::create_dir_all(r_wt.join(".git")).unwrap();
    fs::write(r_wt.join(".git/config"), "[core]\n\tbare = false\n").unwrap();
    fs::write(
        r_wt.join(".git/config.worktree"),
        "\u{FEFF}[core]\n\tautocrlf = false\n",
    )
    .unwrap();
    assert_eq!(
        resolve_windows_autocrlf(&git_bin, &r_wt),
        Some("true"),
        "inactive main-worktree config.worktree without extensions.worktreeConfig must be ignored"
    );

    fs::write(
        r_wt.join(".git/config"),
        "\u{FEFF}[extensions]\n\tworktreeConfig = true\n",
    )
    .unwrap();
    assert_eq!(
        resolve_windows_autocrlf(&git_bin, &r_wt),
        None,
        "main-worktree config.worktree must suppress system autocrlf when extensions.worktreeConfig=true"
    );

    // Live git_command must suppress `-c core.autocrlf=...` on main-worktree config.worktree too.
    let cmd = git_command(&r_wt).expect("git_command");
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(
        !args.iter().any(|a| a.starts_with("core.autocrlf=")),
        "main-worktree config.worktree must suppress -c core.autocrlf=*: {args:?}"
    );

    fs::write(r_wt.join(".git/config"), "[extensions]\n\tworktreeConfig\n").unwrap();
    fs::write(r_wt.join(".git/config.worktree"), "[core]\n\tautocrlf\n").unwrap();
    assert_eq!(resolve_windows_autocrlf(&git_bin, &r_wt), None);

    let _ = fs::remove_dir_all(&td);
}
