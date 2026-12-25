# CoordinationHub

Updated 2026-12-25 for 1.8.0+. This file lists the tree. `AGENTS.md` describes each module and the store. The Python 0.8.0 program that 1.0.0 replaced is not part of this repository.

## Purpose

Live coordination for coding agents: identity, file locks, tasks, messages, handoffs and work claims. Standard library only.

## Layout

| Path | Role |
| --- | --- |
| `src/main.rs` | Process entry |
| `src/lib.rs` | Module root and version |
| `src/cli.rs` | Command line dispatch |
| `src/argparse.rs` | Python 3.12 argparse behaviour: parsing, errors, help |
| `src/cli_catalog.rs` | The 0.8.0 parser's commands, flags and help text |
| `src/cli_cmds.rs` | Command to tool arguments |
| `src/cli_text.rs` | Readable output |
| `src/hooks.rs` | `coordinationhub hook` |
| `src/house.rs` | Background housekeeping and event retention |
| `src/engine.rs` | Tool dispatch |
| `src/groups.rs` | MCP tool groups and their switches |
| `src/mcp.rs` | Stdio JSON-RPC |
| `src/http.rs` | Dashboard, `POST /call` and the event stream |
| `src/waits.rs` | Waiting calls on their own engine |
| `src/db.rs` | Append-only journal, file lock, recovery, compaction |
| `src/json.rs` | Strict JSON parser and writer |
| `src/rand.rs` | Operating-system random bytes |
| `src/validate.rs` | Argument checks |
| `src/act_identity.rs` | Agents |
| `src/act_lock.rs` | Locks, scope checks, wave disjointness (`validate_wave`), conflicts, notifications |
| `src/act_board.rs` | Tasks, messages, leases, spawns, handoffs |
| `src/act_view.rs` | Status, graph, scan, tree, assessment, `who` |
| `src/act_seal.rs` | Seals, plan state, path globs, superseded-area gate, `seam_defect` alerts |
| `src/gate.rs` | `coordinationhub gate`, `plan` and `seals`, read-only |
| `src/git_exec.rs` | Trusted OS `git` binary resolution (never `PATH` `.cmd`/`.bat`), case-insensitive `GIT_*` env scrubbing, `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=NUL`/`/dev/null`, `-c core.fsmonitor=false`, and pure-Rust Windows `core.autocrlf` lookup (UTF-8 BOM, bare boolean, main-worktree `extensions.worktreeConfig`) |
| `src/wave_cli.rs` | `coordinationhub validate-wave` and `seam-defect` CLI subcommands |
| `src/ratchet.rs` | Idea 1.10 Zero-Reuse Failed-Agent Ratchet, lock release on failure/kill, surgical round cap (`<= 2`), and 3-Question Stagnation Breaker (`Gen 3` hard block) |
| `src/seam_waves.rs` | Idea 1.11 upstream-wave-committed & H2 seam-handoff index checks and `prod_writer != test_writer` separation |
| `src/scope_expansion.rs` | Idea 1.11 atomic `check_scope_expansion` with repo confinement, `.git`/`.sigillum` glob protection, and barrier/immutability enforcement |
| `src/wave_barrier.rs` | Idea 1.12 2-Phase Atomic Stage 4 `KEEP` Curation Barrier transitions (`WAVE_VERIFIED -> HEAD_ADVANCED -> WAVE_CLOSED`), git `HEAD` verification, and commit-pause handlers |
| `src/wave_state.rs` | Durable wave barrier records (`WavePhase`, `WaveRecord`, `CommitPause`), state projections, and `lock_barrier_refusal` |
| `src/wave_gov_cli.rs` | Additive CLI subcommands: `session-outcome`, `check-scope-expansion`, and `wave-barrier` |
| `src/root_guard.rs` | Shared Standalone Conventions: dynamic git-root discovery, `$HOME`/root hard refusal (`velum::root`), per-call MCP metadata extraction, and compact JSON shaping (`velum::compact`) |
| `src/velum/mod.rs` | Subset module wrapper for embedded Velum v0.3.4 core (`compact`, `crypto`, `health`, `json`, `json_parse`, `root`, `stamp`) |
| `src/velum/compact.rs` | Velum v0.3.4 compact-by-default JSON/text shaper, copied verbatim |
| `src/velum/crypto.rs` | Velum v0.3.4 SHA-256 module, copied verbatim |
| `src/velum/health.rs` | Velum v0.3.4 5-state `HealthState` and `ReadyEnvelope`, copied verbatim |
| `src/velum/json.rs` | Velum v0.3.4 JSON serializer/AST, copied verbatim |
| `src/velum/json_parse.rs` | Velum v0.3.4 RFC 8259 JSON parser, copied verbatim |
| `src/velum/root.rs` | Velum v0.3.4 dynamic git-root & `$HOME`/filesystem-root guard, copied verbatim |
| `src/velum/stamp.rs` | Velum v0.3.4 canonical stamp (`sha256-c1`, `sha256`) module, copied verbatim |
| `src/util.rs` | Clock, paths, limits, file lock |
| `assets/tools.json` | The 66 tool schemas (the 67th tool, `who`, is added by the engine) |
| `assets/dashboard.html` | Dashboard page |
| `assets/monitor_skill.md` | The skill `init --monitor-skill` installs |
| `examples/bench.rs`, `examples/bench_baseline.txt` | The speed gate and the figures it holds each row to |
| `examples/check_zero_deps.rs`, `examples/check_no_todos.rs`, `examples/check_no_legacy.rs` | CI checks |
| `tests/` | Integration tests; `tests/surface.rs` calls every tool, `tests/argparse_goldens.rs` checks command lines against recorded goldens, `tests/multi_agent.rs` runs three sessions on one hub, `tests/v03_barrier_conventions.rs` & `tests/v03_barrier_qa_regressions.rs` cover wave barriers/conventions & Pass #1 QA (`CH1`/`CH2`/`CH5`/`CH6`/`CH8`), `tests/v03_ratchet_seams.rs` & `tests/v03_ratchet_qa_regressions.rs` cover ratchet/seams & Pass #1 QA (`CH3`/`CH4`/`CH7`), `tests/mr1_regressions.rs` covers `MR1-19` scope/wave-barrier regressions, `tests/p2_qa_regressions.rs` covers Pass #2 Adversarial QA (`CH-P2-1`..`CH-P2-9`), `tests/c1_git_scrub.rs` covers `C1-RT-4` `GIT_*`/fsmonitor/PATH hardening, `tests/c2_regressions.rs` covers Combined Suite #2 (`C2-CB-1`, `C2-CB-7`, `C2-E2E-1`), and `tests/mr2_regressions.rs` covers Meta-Review #2 (`MR2-S-15`) |
| `scripts/release.sh` | Release check; prints the tag command |
| `npm/coordinationhub/`, `npm/coordinationhub-*/` | The npm launcher and the five platform packages the release workflow fills |
| `npm/pack-check.sh` | Packs the npm packages and runs the launcher (CI) |
| `server.json` | The MCP Registry entry |
| `scripts/install-hooks.sh`, `scripts/hooks/pre-commit` | Optional local pre-commit checks |
| `MIGRATION.md` | What changed on purpose |
| `BENCHMARKS.md` | Measured numbers |
| `RELEASING.md` | How a release is made |
| `README.md` | Install, MCP snippets, tool groups |

## Counts

The live MCP tool list has 67 tools: the 66 schemas in `assets/tools.json` plus `who`. `GROUPS` in `src/groups.rs` puts each of the 67 in one of eight groups, and `tests/tool_groups.rs` checks that every listed tool is in exactly one group and that the list has 67.

## Removed in the Rust tree

The Python package, its test tree, pyproject.toml and the files generated from them (the per-module wiki, library.md, the file-health reports, the journal notes) were removed in 1.0.0; 1.4.1 removed the parity harness and the ports of the Python documentation scripts that read them.
