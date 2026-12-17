# CoordinationHub

Updated 2026-12-13 for 1.7.0. This file lists the tree. `AGENTS.md` describes each module and the store. The Python 0.8.0 program that 1.0.0 replaced is not part of this repository.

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
| `src/wave_cli.rs` | `coordinationhub validate-wave` and `seam-defect` CLI subcommands |
| `src/velum/mod.rs` | Subset module wrapper for the embedded Velum core (`crypto`, `stamp`) |
| `src/velum/crypto.rs` | Velum's SHA-256 module, copied verbatim |
| `src/velum/stamp.rs` | Velum's canonical stamp (`sha256-c1`, `sha256`) module, copied verbatim |
| `src/util.rs` | Clock, paths, limits, file lock |
| `assets/tools.json` | The 63 tool schemas (the 64th tool, `who`, is added by the engine) |
| `assets/dashboard.html` | Dashboard page |
| `assets/monitor_skill.md` | The skill `init --monitor-skill` installs |
| `examples/bench.rs`, `examples/bench_baseline.txt` | The speed gate and the figures it holds each row to |
| `examples/check_zero_deps.rs`, `examples/check_no_todos.rs`, `examples/check_no_legacy.rs` | CI checks |
| `tests/` | Integration tests; `tests/surface.rs` calls every tool, `tests/argparse_goldens.rs` checks command lines against recorded goldens, `tests/multi_agent.rs` runs three sessions on one hub |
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

The live MCP tool list has 64 tools: the 63 schemas in `assets/tools.json` plus `who`. `GROUPS` in `src/groups.rs` puts each of the 64 in one of eight groups, and `tests/tool_groups.rs` checks that every listed tool is in exactly one group and that the list has 64.

## Removed in the Rust tree

The Python package, its test tree, pyproject.toml and the files generated from them (the per-module wiki, library.md, the file-health reports, the journal notes) were removed in 1.0.0; 1.4.1 removed the parity harness and the ports of the Python documentation scripts that read them.
