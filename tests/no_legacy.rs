//! The old Python program stays out: no workflow, test, example or script
//! fetches, installs or starts it, and no guide names its tag or branch.
//! The check itself is `examples/check_no_legacy.rs`; CI also runs it.

#[path = "../examples/check_no_legacy.rs"]
#[allow(dead_code)]
mod check_no_legacy;

use std::path::Path;

#[test]
fn nothing_starts_or_names_the_old_program() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let found = check_no_legacy::problems(root);
    assert!(found.is_empty(), "{found:#?}");
}

#[test]
fn the_check_reads_workflows_tests_examples_scripts_and_guides() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let files = check_no_legacy::files(root);
    for expected in [
        ".github/workflows/ci.yml",
        ".github/workflows/benchmark-gate.yml",
        "tests/no_legacy.rs",
        "examples/bench.rs",
        "scripts/release.sh",
        "src/act_view.rs",
        "AGENTS.md",
        "MIGRATION.md",
    ] {
        assert!(files.iter().any(|f| f == expected), "{expected} not walked");
    }
    assert!(!files
        .iter()
        .any(|f| f == "CHANGELOG.md" || f == "LLM_Development.md"));
}

#[test]
fn each_way_back_is_caught() {
    let tag = concat!("pre-", "rust-", "python", "-legacy");
    let workflow = [
        format!("run: git fetch --force origin tag {tag}"),
        format!("uses: actions/{}@v5", concat!("setup-", "python")),
        format!(
            "run: {} -m {} \"{}1.30.0\"",
            "python",
            concat!("pip ", "install"),
            concat!("mcp", "==")
        ),
        format!("run: {} tests", concat!("py", "test")),
        format!("env: {}=/tmp/py", concat!("PYTHON", "PATH")),
        format!(
            "run: cargo run --example bench -- bin {} python",
            concat!("--", "python")
        ),
        format!("let p = {}3\");", concat!("Command::new(\"py", "thon")),
    ]
    .join("\n");
    let found = check_no_legacy::hits(".github/workflows/x.yml", &workflow);
    for line in 1..=7 {
        assert!(
            found
                .iter()
                .any(|hit| hit.starts_with(&format!(".github/workflows/x.yml:{line}:"))),
            "line {line} not caught: {found:#?}"
        );
    }
}

#[test]
fn guides_are_held_to_the_tag_and_product_uses_are_allowed_by_path() {
    let install = format!(
        "Replace `{} coordinationhub` with the binary.",
        concat!("pip ", "install")
    );
    assert!(check_no_legacy::hits("MIGRATION.md", &install).is_empty());
    let tag = format!(
        "The tree is at `{}`.",
        concat!("pre-", "rust-", "python", "-legacy")
    );
    assert_eq!(check_no_legacy::hits("MIGRATION.md", &tag).len(), 2);
    // The same install text in a test or another source file is caught.
    assert_eq!(check_no_legacy::hits("tests/x.rs", &install).len(), 1);
    assert_eq!(check_no_legacy::hits("src/engine.rs", &install).len(), 1);
    // The YAML error reply in src/act_view.rs is allowed, and only there.
    assert!(check_no_legacy::hits("src/act_view.rs", &install).is_empty());
    let started = format!("{}3\")", concat!("Command::new(\"py", "thon"));
    assert_eq!(check_no_legacy::hits("src/act_view.rs", &started).len(), 1);
}
