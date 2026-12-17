# AGENTS.md: CoordinationHub

Single-file reference for AI coding agents working in or integrating with CoordinationHub (`v1.7.0`). See `README.md` for user docs, `MIGRATION.md` for 0.8.0 differences, `CHANGELOG.md` for releases, and `COMPLETE_PROJECT_DOCUMENTATION.md` for extended architecture notes.

## Purpose & Suite Role

CoordinationHub is the **live multi-agent coordination, lock, seal-registry, and write-gate owner** of the IronAdamant suite (Mem-Harness): agent identity and lineage, file and line-range locks, task board with dependencies, work intents, messages, broadcasts, handoffs and hand-backs, coordinator lease, sub-agent spawn registry, Sigillum seal registry, plan state, pre-wave scope validation, seam-defect signaling, and an offline HTTP dashboard (`serve`, `serve-sse`).

- **Single-owner boundary:** CoordinationHub owns live `locks`, `tasks`, `messages`, `seals`, plan state, and the write gate.
- **Out of scope:** Shared handoff notes (Relatum), private agent scratchpads and cost ledgers (Libellus), standalone hashing or signature verification (Sigillum), code maps (stele-context), verified code-change plans (Trammel), test impact (Chisel). CoordinationHub records seals for external refs without reading other tools' stores.
- **Zero legacy:** Version 1.0.0 replaced the older Python 0.8.0 program with one std-only Rust binary. There is no Python package and no SQLite here (`examples/check_no_legacy.rs` and `tests/no_legacy.rs` enforce this).

## Hard Invariants

- **Std only (zero third-party crates):** `[dependencies]` and `[dev-dependencies]` in `Cargo.toml` stay empty, no build script, and `Cargo.lock` holds strictly 1 package (`coordinationhub`). OS calls use hand-declared FFI in `src/util.rs` and `src/rand.rs`. Enforced by `examples/check_zero_deps.rs`.
- **Rust 1.83 pinned:** `rust-toolchain.toml` pins 1.83.0 and `Cargo.toml` sets `rust-version = "1.83"`. Do not raise either.
- **Frozen `src/velum/`:** Verbatim subset (`src/velum/crypto.rs`, `src/velum/stamp.rs`) copied from Velum's core; never edit the copied files (`tests/velum_copy.rs` verifies pinned SHA-256 hashes and runs the stamp conformance vectors in `tests/sigillum/vectors.json`).
- **Read-side non-creation (#153):** Read-only CLI commands (`gate`, `plan`, `seals`, `validate-wave`, `ready`, `doctor`) must never create `.coordinationhub/`, take write locks, or register agents on an untouched repo.
- **Recorded behaviour & goldens:** `tests/argparse_goldens.rs` and `src/cli_catalog.rs` lock CLI help, flags, and error shapes from 0.8.0. Additive subcommands (`hook`, `ready`, `gate`, `plan`, `seals`, `validate-wave`, `seam-defect`) dispatch before the argparse port so top-level help and goldens stay intact.
- **Strict vs stored JSON:** Parse incoming requests with `json::parse` (strict RFC 8259, depth 128, finite numbers, no duplicate keys, 1,000,000 byte frame limit). Always read journal and stored text with `parse_journal` or `parse_stored` in `src/json.rs`. MCP replies use compact JSON (`json::dumps_tight`).
- **Benchmark gate & hygiene:** `examples/bench.rs` must stay within `3x + 0.02 s` of `examples/bench_baseline.txt`. Zero unfinished markers in `src/` or `tests/` (`examples/check_no_todos.rs`).
- **Doc path & size contract (`tests/doc_paths.rs`):** Every inline code path or relative link outside fenced blocks in `AGENTS.md`, `CLAUDE.md`, and `COMPLETE_PROJECT_DOCUMENTATION.md` must exist in the repository tree, and `AGENTS.md` must stay strictly under 12 KB (12,288 bytes LF).

## Section 2 (`v1.7.0`) Features & Schemas

- **Write-gate scope enforcement (`src/gate.rs`, `src/act_lock.rs`):** `coordinationhub gate PATH --agent-id AGENT [--json]` checks superseded plan globs, other agents' live locks, and the caller's declared `scope` (prefixes plus `*`, `?`, `**` globs) even with no prior `acquire_lock`. Denies with `{"allow":false,"reason":...,"scope_violation":{...}}` (exit 1; allow exit 0; error exit 2).
- **Project-root path anchoring (`src/util.rs`):** `util::normalize_path` anchors relative lock and scope paths against `--project-root` rather than process CWD.
- **Coordinator depth cap (`src/act_identity.rs`):** `register_agent` enforces `MAX_COORDINATOR_DEPTH = 2` (`D0 -> D1 -> D2 -> STOP`), rejecting depth > 2, empty `parent_id`, self-parenting, cycles, and unregistered or dangling parent chains.
- **Pre-wave scope disjointness (`validate_wave` MCP tool in `locks`, `readOnlyHint: true`; CLI `coordinationhub validate-wave` in `src/wave_cli.rs`):** Checks exact pairwise glob and prefix disjointness across explicit `--agent AGENT=GLOB[,GLOB...]` or `--spec` or all active agents (unscoped agents overlap every other agent; empty waves or missing stores return `valid: false` with `why_empty`; capped at 100 agents / 1,000 globs; runs outside the store lock; exit 0 disjoint, 1 overlap or nothing to check, 2 error).
- **Typed `SEAM_DEFECT_SIGNAL` (`seam_defect` MCP tool in `seals`; CLI `coordinationhub seam-defect` in `src/wave_cli.rs` & `src/act_seal.rs`):** Notifies root coordinator(s) with affected peers and suggested `plan_supersede` args; enforces hard per-`seam_id` cap `MAX_SEAM_REOPENS = 1` (`REOPEN_UPSTREAM` exit 0 on first signal, `HALT_ESCALATE` exit 1 on second signal).
- **Antigravity (AGY) hooks & fallback (`src/hooks.rs`, `src/mcp.rs`):** `hook` recognises AGY payloads (`hookEventName`, `conversationId`, `toolCall`) using the `agy` prefix; MCP group config reads `AGENTS.md` first and falls back to GEMINI.md when absent.

## Module Map

- `src/main.rs` & `src/lib.rs`: Entrypoint, crate modules, and `VERSION`.
- `src/cli.rs`, `src/argparse.rs`, `src/cli_catalog.rs`, `src/cli_cmds.rs`, `src/cli_text.rs`: CLI dispatch, CPython-compatible argparse port, command catalog, argument mapping, and text formatters.
- `src/engine.rs`, `src/validate.rs`, `src/names.rs`, `src/ready.rs`: `Engine::open`, MCP and CLI dispatch (`assets/tools.json` validation + additive `who`), `MEM_HARNESS_TOOL_PREFIX`, and `ready`.
- `src/mcp.rs`, `src/groups.rs`, `src/http.rs`, `src/waits.rs`: Stdio MCP server (newline and Content-Length frames, 1,000,000 byte cap), 8 tool groups, HTTP and SSE dashboard server (`assets/dashboard.html`), and threaded blocking waits.
- `src/hooks.rs`, `src/house.rs`: IDE hook handler (`cc` and `agy`, prompt redaction) and background reaper (stale agents, expired locks, event retention).
- `src/db.rs`, `src/json.rs`, `src/util.rs`, `src/rand.rs`: In-memory `State`, append-only journal (`coordination.jsonl`), lock (`coordination.lock`), torn-tail recovery, compaction, strict and tolerant JSON, FFI locks and OS randomness.
- `src/act_identity.rs`: Registration, depth-2 lineage guard, heartbeat and `touch`, deregistration, quiet-agent reaping.
- `src/act_lock.rs`: Whole-file and line-range locks, batch locks (`best_effort`), scope matching, `validate_wave`, conflicts, change notifications.
- `src/act_board.rs`: Tasks, subtasks, atomic claims, dependencies, messages, broadcasts, handoffs, hand-backs, work intents, coordinator lease, spawns.
- `src/act_view.rs`: Status, coordination spec, project scan, agent trees, assessment, `who`, dashboard rows.
- `src/act_seal.rs`, `src/gate.rs`, `src/wave_cli.rs`, `src/velum/`: Seals, plan state, `seam_defect`, read-only `gate`, `plan`, `seals`, `validate-wave`, `seam-defect`, and frozen Velum core subset (`src/velum/crypto.rs`, `src/velum/stamp.rs`).
- `assets/tools.json`, `assets/dashboard.html`, `assets/monitor_skill.md`: 63 tool schemas (plus engine-added `who` = 64 tools), dashboard HTML, monitor skill.
- `examples/` & `tests/` & `npm/` & `server.json`: CI checks (`examples/check_zero_deps.rs`, `examples/check_no_todos.rs`, `examples/check_no_legacy.rs`, `examples/bench.rs`), integration suites (`tests/section2.rs`, `tests/doc_paths.rs`, `tests/tool_groups.rs`, `tests/velum_copy.rs`, `tests/surface.rs`), npm packages (`npm/pack-check.sh`), MCP Registry entry.

## How State Is Stored

- **Store root:** `--storage-dir`, else `.coordinationhub/` at project root (`--project-root`, `COORDINATIONHUB_PROJECT_ROOT`, nearest git folder), else home `.coordinationhub/`.
- **Journal & locks:** `coordination.jsonl` holds `put`, `del`, and `ids` JSON lines. Calls take `coordination.lock` (max 30 s via `COORDINATIONHUB_LOCK_WAIT_S`), read deltas, apply mutations, and append in one write (set `COORDINATIONHUB_FSYNC=1` for fsync).
- **Recovery & compaction:** Unreadable trailing records move aside to torn or unreadable sidecar files with one stderr notice. Retention drops events older than 7 days (`COORDINATIONHUB_EVENTS_MAX_AGE_S`). Compaction rewrites journals > 1 MiB (`COORDINATIONHUB_COMPACT_MIN_BYTES`) with > 2x dead rows via temp file + rename and grows `coordination.lock` by 1 byte to trigger peer reload.

## Choosing groups

The 64 MCP tools live in 8 groups (`GROUPS` in `src/groups.rs`; 63 in `assets/tools.json` plus `who`). `core` is always on. Projects pick groups in the first fenced `agent-tools` block of `AGENTS.md` (with GEMINI.md fallback); `COORDINATIONHUB_TOOLS` and `COORDINATIONHUB_DISABLE` override per key. Errors surface in `initialize` and `status` (`tool_groups_warning`) without crashing the server. CLI ignores group switches.

| Group | Tools | Purpose |
| --- | ---: | --- |
| `core` | 5 | register, heartbeat, deregister, list agents, status |
| `locks` | 14 | file locks, coordinator lease, intents, `validate_wave`, `who` |
| `tasks` | 9 | shared task board, dependencies, assignment, waits, failures |
| `messages` | 13 | messages, broadcasts, handoffs, hand-backs, change notifications |
| `spawn` | 8 | sub-agent spawn registry |
| `agents` | 5 | lineage, agent status, file-to-agent map |
| `diagnostics` | 3 | project scan, coordination spec, assessment |
| `seals` | 7 | seals, plan state, superseded gate, `seam_defect` |

Examples below belong in a triple-backtick `agent-tools` block in downstream projects (fenced as `text` here so this repo's own MCP server stays unconfigured for `tests/tool_groups.rs`):

```text
# Multi-agent checkout
coordinationhub: tools locks, tasks, messages
trammel: disable locks
chisel: disable locks

# Solo agent
coordinationhub: tools core
```

## Build, Lint & Test Commands

```bash
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo run --release --example check_zero_deps
cargo run --release --example check_no_todos
cargo run --release --example check_no_legacy
cargo build --release --locked
```

Before PRs, also check `bash npm/pack-check.sh` and `examples/bench.rs` (Linux CI baseline). Keep `LLM_Development.md` and `CHANGELOG.md` updated for significant code changes.

## Gotchas & Safety Notes

- **Never put an `agent-tools` fence in this `AGENTS.md`:** `tests/tool_groups.rs` asserts `agent_tools_block` is `None` and `## Choosing groups` is present.
- **Keep `AGENTS.md` under 12 KB and every backticked path valid:** `tests/doc_paths.rs` checks every path-like inline code span against the repo tree.
- **Never edit `tests/argparse_goldens.rs` casually:** Only update goldens for deliberate, documented CLI changes.
- **No `README.md` or `AGENTS.md` `include_str!` in `src/`:** Embedded assets are `assets/tools.json`, `assets/dashboard.html`, and `assets/monitor_skill.md`.
