# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

**Read `AGENTS.md` first.** It is the guide for this repository: the module map, how the store works, the hard rules, the checks a pull request must pass, and the tool groups. This file adds only the command list and the points most often missed.

## What this is

CoordinationHub is a shared coordination layer for coding agents on one project, as one std-only Rust binary: **zero crates, no build script, nothing needed at run time.** Version 1.0.0 rewrote the Python 0.8.0 program; that program is not part of this repository, and the older Python releases on PyPI are frozen and unsupported. Nothing here fetches, installs or runs it (`check_no_legacy` enforces that).

## Commands

```bash
cargo build --release
cargo test --release                                   # all tests
cargo clippy --all-targets -- -D warnings              # CI fails on any warning
cargo run --release --example check_zero_deps          # Cargo.toml must have no dependencies
cargo run --release --example check_no_todos           # no unfinished markers in src, tests
cargo run --release --example check_no_legacy          # nothing starts the old Python program
cargo run --release --example bench -- target/release/coordinationhub   # speed gate (examples/bench_baseline.txt)
```

On Windows pass `target/release/coordinationhub.exe`. The bench figures come from CI's Linux runner, so its verdict means something only there.

## Points most often missed

- Behaviour is defined by the recorded goldens and this repository's own tests. Every tool, command, flag and reply shape stays as it is unless a change is deliberate; a deliberate change updates the tests and goldens it touches, `CHANGELOG.md`, and `MIGRATION.md` when it differs from what 0.8.0 users knew.
- Read JSON that comes back from the store with `json::parse_journal` or `json::parse_stored`, never `json::parse` (strict: depth 128, finite numbers, no duplicate keys).
- `src/cli_catalog.rs` holds the command line's tables; change a row only for a deliberate command-line change, together with its goldens.
- Goldens in `tests/argparse_goldens.rs` are the answers the command line has always given. Do not edit them to make a failure pass; one changes only with a deliberate, documented behaviour change.
- MCP tool replies are compact JSON (`json::dumps_tight`); errors say what is wrong, which field, what is expected and what to do next.
- No benchmark row may get slower than `examples/bench_baseline.txt` allows (`benchmark-gate` in CI), and the code builds with Rust 1.83 (`rust-toolchain.toml`).
- Add an entry at the top of `LLM_Development.md` for significant changes.
