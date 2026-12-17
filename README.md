# CoordinationHub

**Air-traffic control for multiple AI coding assistants working on the same codebase.**

When several AI coding assistants (or parallel sub-agents) edit the same repository at the same time, things collide quickly: two assistants overwrite the same file, duplicate each other's tasks, keep building on a plan the lead already cancelled, or quietly hang without telling anyone.

CoordinationHub gives your AI assistants a single shared control board right inside the project—tracking who is active, who owns which files, what tasks are open, which plans are current, and when a wave of parallel work is safe to launch—plus a live offline browser dashboard so humans can watch everything in real time.

## Why It Matters (Plain English)

Think of CoordinationHub like **a shared team whiteboard combined with file check-out locks and pre-flight safety checks**:

- **No more file collisions:** Assistants lock files (or exact line ranges) before editing. If someone else holds a file—or if an assistant tries to edit outside its assigned folders—the write gate stops the edit immediately and says who to coordinate with instead.
- **Catch overlapping parallel work before launch:** Before dispatching a wave of parallel helpers, `validate-wave` checks every helper's assigned folder/file scope up front so two assistants are never sent into the same files by mistake.
- **Stop runaway sub-agent nesting:** Delegation depth is capped cleanly (`Lead -> Coordinator -> Worker`, depth 2 max), preventing endless chains of sub-agents spawning more sub-agents.
- **Stop work on cancelled plans immediately:** When a lead changes direction and marks an area superseded, every assistant working in that area is blocked at the gate before making wasted edits.
- **Escalate interface mismatches without infinite loops:** If a downstream worker finds a contract bug between two components, it raises a structured `seam-defect` alert to the lead—capped at one automatic reopen so teams escalate to a human instead of looping forever.
- **Spot quiet or stuck assistants at a glance:** Every tool call counts as a heartbeat; stalled assistants surface at the top of `status`, and completed hand-backs survive session restarts.
- **Zero bloat, zero cloud service:** One standalone Rust binary built purely from the standard library (zero third-party crates, no SQLite, no Python, no account).

### Everyday Example

A lead assistant splits an API retry task and its test suite across workers:

1. The lead registers itself (`planner`) and checks that worker scopes (`src/api/**` vs `tests/**`) do not overlap with `validate-wave`.
2. Worker 1 claims task `T-api`, locks `src/api.rs`, implements the retry logic, hands back its summary, and releases the lock.
3. If another assistant tries to claim `T-api` or edit `src/api.rs` while Worker 1 holds it, CoordinationHub refuses immediately and names the holder.
4. Once `T-api` completes, dependent task `T-tests` unlocks automatically for the next worker.

---

## Technical Reference

> **AI coding agents:** Read [AGENTS.md](AGENTS.md) first for the single-file repository guide, module map, hard invariants, journal format, 64-tool group table, and PR verification commands. See also [MIGRATION.md](MIGRATION.md), [BENCHMARKS.md](BENCHMARKS.md), [RELEASING.md](RELEASING.md), and [CHANGELOG.md](CHANGELOG.md).

### Architecture & Zero-Dependency Guarantee

CoordinationHub (`v1.7.0`) is one std-only Rust binary (`[dependencies]` and `[dev-dependencies]` empty, no build script, `Cargo.lock` holds strictly 1 package; Rust `1.83`). It exposes three surfaces over a single append-only journal (`coordination.jsonl`):

- **MCP stdio server:** `coordinationhub serve-mcp` (64 tools across 8 groups, compact JSON replies)
- **CLI:** `coordinationhub <command>` (plus additive read-only/wave subcommands)
- **HTTP API & live dashboard:** `coordinationhub serve` (port `9877`) and `coordinationhub serve-sse` (port `9898`, self-contained HTML dashboard)

Version 1.0.0 replaced the earlier Python 0.8.0 program with matching commands, flags, and replies; that older program is frozen, unsupported, and not part of this repository (enforced by `check_no_legacy`). `coordinationhub --version` prints the installed version.

### What's New in `v1.7.0` (Section 2 Evolution & AGY Support)

1. **Enforced write-gate scope checks (`src/gate.rs`):** `coordinationhub gate PATH --agent-id AGENT [--json]` now enforces declared agent `scope` prefixes and globs (`*`, `?`, `**`) in addition to superseded plan areas and other agents' live locks—even when no `acquire_lock` was called. Returns `{"allow":false,"reason":...,"scope_violation":{...}}` and exits `1`. Pure read-only (`#153`: takes no lock, registers no agent, creates no store).
2. **`--project-root` path anchoring (`src/util.rs`):** Relative lock and scope paths anchor against `--project-root` rather than process CWD.
3. **Coordinator lineage depth cap (`src/act_identity.rs`):** `register_agent` enforces `max_coordinator_depth: 2` (`D0 -> D1 -> D2 -> STOP`) and strict acyclicity when `parent_id` is supplied, rejecting depth > 2, self-parenting, cycles, and unregistered or dangling parent chains.
4. **Pre-wave static `write_set` disjointness (`validate_wave` / `coordinationhub validate-wave`):** Read-only MCP tool (`locks` group, `readOnlyHint: true`, 64 MCP tools total) and CLI command checking pairwise glob/prefix disjointness across candidate wave scopes (or every active agent when omitted; unscoped agents overlap all others, and empty waves or missing stores return `valid: false` with `why_empty`). Runs outside the store lock and caps input at 100 agents / 1,000 globs; CLI exits `0` disjoint, `1` overlap or nothing to check, `2` error.
5. **Typed cross-wave `SEAM_DEFECT_SIGNAL` (`seam_defect` / `coordinationhub seam-defect`):** New MCP tool (`seals` group) and CLI command notifying root coordinator(s) with affected peers and suggested `plan_supersede` arguments while enforcing a hard per-`seam_id` reopen cap of `reopen_count <= 1` (`REOPEN_UPSTREAM` exit `0`, `HALT_ESCALATE` exit `1` on a second signal).
6. **Antigravity (AGY) support:** `coordinationhub hook` accepts AGY hook payloads (`hookEventName`, `conversationId`, `toolCall`) with host-derived `agy` prefix, and MCP tool-group config reads `AGENTS.md` with `GEMINI.md` fallback.

### Install

From npm (Linux/macOS x64 & arm64, Windows x64; Node 18+ zero-dependency launcher):

```bash
npm install -g @iron_adamant/coordinationhub    # installs `coordinationhub`
npx -y @iron_adamant/coordinationhub --version  # or run without installing
```

From source (Rust 1.83+):

```bash
cargo install --path . --locked                 # builds and installs `coordinationhub`
```

Optional setup & health check:

```bash
coordinationhub init                            # optional: IDE hooks in ~/.coordinationhub/hooks.json
coordinationhub doctor                          # verify journal and setup without mutating state
```

Tagged releases ship prebuilt archives with `SHA256SUMS`, publish to npm (`@iron_adamant/coordinationhub` + platform packages), and register in the MCP Registry as `io.github.IronAdamant/coordinationhub`.

### Connect an Agent (MCP)

Claude Code (`.mcp.json`), Cursor (`.cursor/mcp.json`), or any stdio MCP host:

```json
{
  "mcpServers": {
    "coordinationhub": {
      "command": "coordinationhub",
      "args": ["serve-mcp"]
    }
  }
}
```

Or without global install via `npx`: `"command": "npx", "args": ["-y", "@iron_adamant/coordinationhub", "serve-mcp"]`.
In Antigravity (AGY): `agy mcp add coordinationhub -- coordinationhub serve-mcp`.

Store location: `.coordinationhub/` at project root (`--project-root`, `COORDINATIONHUB_PROJECT_ROOT`, or nearest `.git`), else `~/.coordinationhub/` (or `--storage-dir` / `COORDINATIONHUB_STORAGE_DIR`).

### CLI & MCP Examples

```bash
# Register agents (root D0 and child D1), validate disjoint wave scopes
coordinationhub register planner
coordinationhub register worker-1 --parent-id planner
coordinationhub validate-wave --agent worker-1=src/api/** --agent worker-2=tests/** --json

# Tasks, atomic claims, locks (whole file or line range, batch all-or-none or --best-effort)
coordinationhub create-task T-api planner "add retry to fetch()"
coordinationhub create-task T-tests planner "test the retry path" --depends-on T-api
coordinationhub assign-task T-api worker-1
coordinationhub assign-task T-api planner           # refused: held by worker-1 (exit 4)
coordinationhub acquire-lock src/api.rs worker-1
coordinationhub acquire-lock src/api.rs src/util.rs planner  # all or none (exit 4); --best-effort takes free ones
coordinationhub gate src/api.rs --agent-id worker-1 --json   # read-only allow/deny check
coordinationhub update-task-status T-api completed --summary "3 tries with backoff"
coordinationhub release-lock src/api.rs worker-1
coordinationhub get-available-tasks                 # T-tests is open now

# Cross-wave seam defect escalation, readiness, plan & seal inspection
coordinationhub seam-defect --seam-id api-retry-v1 --reporter worker-2 \
  --clause "retry returns backoff_ms" --evidence "tests/retry.rs:42" \
  --delta "add backoff_ms field" --path "src/api/**" --json
coordinationhub ready --json
coordinationhub plan --json
coordinationhub seals --json --state open --limit 6
```

Add `--json` to any command for machine-readable output; `coordinationhub <command> --help` lists every flag. Over MCP the corresponding calls are `register_agent`, `validate_wave`, `create_task`, `assign_task`, `acquire_lock`, `update_task_status`, `release_lock`, `get_available_tasks`, `seam_defect`, `seal_put`, `seal_check`, `seal_ls`, `plan_set`, `plan_supersede`, and `plan_get`.

### How It Works

- **Single append-only journal:** `coordination.jsonl` under an exclusive file lock (`coordination.lock`, waiting up to `30 s` via `COORDINATIONHUB_LOCK_WAIT_S`). Each call reads only appended deltas, applies its update, and appends changed rows in one write.
- **Strict JSON & recovery:** Incoming requests enforce strict RFC 8259 JSON (no duplicate keys, max depth `128`, finite numbers in `[-1e15, 1e15]`, max frame/body `1,000,000` bytes). Stored data reads back tolerantly (up to depth `320`). An incomplete trailing record moves to `coordination.jsonl.<UTC>.torn` (or `.unreadable`), notifies stderr once, and continues. Old events (`> 7 days` via `COORDINATIONHUB_EVENTS_MAX_AGE_S`) are pruned; journals exceeding `1 MiB` (`COORDINATIONHUB_COMPACT_MIN_BYTES`) with `> 2x` historical rows compact atomically via temp file + rename. Set `COORDINATIONHUB_FSYNC=1` for per-commit fsync (off by default: ~1.2 ms vs 2-5 ms on Windows 11 SSD).
- **Agents, locks & heartbeats:** Any call carrying `agent_id` counts as a heartbeat and renews locks with `< 50%` TTL remaining. Quiet agents are marked stopped after `600 s` (`COORDINATIONHUB_AGENTS_STALE_TIMEOUT_S`) and listed first in `status` / `list_agents`; their next heartbeat revives them (`revived: true`). Line-range locks (`region_start`..`region_end`) are 1-based inclusive. Lapsed locks are reported on release/refresh/heartbeat/deregister.
- **Background waits:** `get_notifications` (`timeout_s`), `wait_for_*`, `await_*`, and `acquire_lock` (`retry`) run on dedicated threads so they never block other calls, honour client cancel, and cap at `600 s` (`COORDINATIONHUB_MAX_WAIT_S`).
- **Handoffs & hand-backs:** Formal handoffs use `broadcast` (`handoff_targets`), `acknowledge_handoff`, `complete_handoff`, and `wait_for_handoff`. Agents call `hand_back` before ending so a restarted lead reads waiting summaries via `get_hand_backs`.
- **Seals, plan state & write gate:** `seal_put` records `<tool>:<reference>` work seals (`open`, `done` with verified `file:` deliverables, `superseded`) using an unedited embedded subset of [Velum](https://github.com/IronAdamant/Velum)'s core (`src/velum/crypto.rs` and `src/velum/stamp.rs`). Root agents manage `plan_set` / `plan_supersede` / `plan_get` (with `plan_stamp`). `acquire_lock`, `hook`, and read-only `gate` block superseded globs, other agents' locks, and scope violations.
- **IDE hooks:** `coordinationhub hook` handles Claude Code (`cc`) and Antigravity (`agy`) lifecycle and PreToolUse/PostToolUse write events, locks files before edits, assigns per-subagent IDs (`<session>.<type>.<n>`), and redacts sensitive prompt tokens.
- **Suite integration:** Works alongside [Relatum](https://github.com/IronAdamant/Relatum), [Libellus](https://github.com/IronAdamant/Libellus), [Sigillum](https://github.com/IronAdamant/Sigillum), [stele-context](https://github.com/IronAdamant/stele-context), [Trammel](https://github.com/IronAdamant/Trammel), and [Chisel](https://github.com/IronAdamant/Chisel) without duplicating their roles. Behind Mem-Harness (`MEM_HARNESS_TOOL_PREFIX`), hints carry the prefix and omit disabled tools.

### HTTP Server & Dashboard

`coordinationhub serve` (port `9877`, HTTP API) and `coordinationhub serve-sse` (port `9898`, adds dashboard) bind `127.0.0.1` by default:

- **Auth & browser safety:** Random 16-byte OS bearer token (`Authorization: Bearer <token>` on all paths except `/` and `/health`; disable only on loopback with `--no-auth`). `serve-sse` prints `Dashboard: http://127.0.0.1:9898/#token=<token>`; the page stores the token in tab memory and strips it from the URL bar. Strict `Host` (`421`), `Origin` (`403`), and `Content-Type: application/json` (`415`) checks prevent cross-site / DNS-rebinding abuse.
- **Limits:** `256` max concurrent connections (`COORDINATIONHUB_MAX_CONNECTIONS`, `503`), `64` concurrent waits (`503`), `1,000,000` byte body (`413`), `64 KiB` headers (`431`), `5 s` header / `30 s` body timeout (`408`), max `4` SSE streams per IP (`429`), max `600 s` SSE/wait duration.

### Tool Groups (64 MCP Tools Across 8 Groups)

Switch off unused groups in client `env` (`COORDINATIONHUB_TOOLS` allowlist + `core`, `COORDINATIONHUB_DISABLE` applied after; invalid names or disabling `core` exit `2`) or per project in `AGENTS.md` / `GEMINI.md`:

| Group | Count | Tools | Overlaps with |
| --- | ---: | --- | --- |
| `core` (always on) | 5 | `register_agent`, `heartbeat`, `deregister_agent`, `list_agents`, `status` | |
| `locks` | 14 | `acquire_lock`, `release_lock`, `refresh_lock`, `get_lock_status`, `list_locks`, `admin_locks`, `wait_for_locks`, `get_conflicts`, `get_contention_hotspots`, `manage_work_intents`, `acquire_coordinator_lease`, `manage_leases`, `validate_wave`, `who` | Chisel locks, Trammel step claims |
| `tasks` | 9 | `create_task`, `create_subtask`, `assign_task`, `update_task_status`, `query_tasks`, `get_available_tasks`, `wait_for_task`, `task_failures`, `manage_dependencies` | Trammel plans |
| `messages` | 13 | `send_message`, `manage_messages`, `broadcast`, `acknowledge_broadcast`, `wait_for_broadcast_acks`, `hand_back`, `get_hand_backs`, `acknowledge_handoff`, `complete_handoff`, `cancel_handoff`, `wait_for_handoff`, `notify_change`, `get_notifications` | |
| `spawn` | 8 | `spawn_subagent`, `report_subagent_spawned`, `get_pending_spawns`, `await_subagent_registration`, `request_subagent_deregistration`, `is_subagent_stop_requested`, `await_subagent_stopped`, `await_agent` | |
| `agents` | 5 | `get_agent_relations`, `get_agent_tree`, `get_agent_status`, `update_agent_status`, `get_file_agent_map` | |
| `diagnostics` | 3 | `scan_project`, `load_coordination_spec`, `run_assessment` | |
| `seals` | 7 | `seal_put`, `seal_check`, `seal_ls`, `plan_set`, `plan_supersede`, `plan_get`, `seam_defect` | Libellus and Relatum stamps (hub records them; never reads their stores) |

Lean 24-tool set cuts `tools/list` schema size roughly in half (`19,660` bytes vs `39,097` bytes measured on 1.3.0):

```json
"env": {"COORDINATIONHUB_TOOLS": "acquire_lock,release_lock,list_locks,who,acquire_coordinator_lease,manage_leases,create_task,assign_task,update_task_status,get_available_tasks,query_tasks,wait_for_task,send_message,manage_messages,get_notifications,broadcast,acknowledge_handoff,complete_handoff,wait_for_handoff"}
```

#### Choosing Groups in `AGENTS.md` (or `GEMINI.md`)

Put lines inside the first `agent-tools` fenced block in your project's `AGENTS.md` (or `GEMINI.md` fallback). The server stats the file per request and sends `notifications/tools/list_changed` without restart:

```agent-tools
# Multi-agent checkout: CoordinationHub owns locks, tasks and messages
coordinationhub: tools locks, tasks, messages
trammel: disable locks
chisel: disable locks
```

Solo agent (no locking or messaging needed):

```agent-tools
coordinationhub: tools core
```

### Performance & Known Limits

1.4.0 on GitHub `ubuntu-latest` over MCP stdio, median of 3 runs (`examples/bench_baseline.txt`; CI `benchmark-gate` fails if any row exceeds `3x + 0.02 s`; see [BENCHMARKS.md](BENCHMARKS.md)):

| Operation | Seconds |
| --- | ---: |
| startup and status | 0.0017 |
| status x450 after 450 agents | 0.0140 |
| register x200 | 0.0539 |
| lock x200 | 0.0319 |
| get_agent_tree x20 after 200 agents | 0.0700 |

Known limits:
- High-churn stores retain events within `COORDINATIONHUB_EVENTS_MAX_AGE_S` (7 days default); lower it if compaction needs to run sooner.
- Linux requires glibc >= 2.25 or musl >= 1.1.20 for `getrandom`.

### Exit Codes

| Code | Meaning |
| --- | --- |
| `0` | Done / allow (`gate`) / disjoint (`validate-wave`) / reopen allowed (`seam-defect`) |
| `1` | Error, `gate` deny, `validate-wave` overlap or nothing to check, `seam-defect` `HALT_ESCALATE`, invalid spec, or failed `doctor` check |
| `2` | Usage error or invalid `COORDINATIONHUB_TOOLS` / `COORDINATIONHUB_DISABLE` |
| `3` | Not found (`assign-task`, `cancel-spawn`, `request-subagent-deregistration`) |
| `4` | Held by another agent (`acquire-lock`, `assign-task`, `refresh-coordinator-lease`) |

### Environment Variables

| Variable | Role |
| --- | --- |
| `COORDINATIONHUB_STORAGE_DIR`, `COORDINATIONHUB_PROJECT_ROOT` | Store and project root for `serve-mcp` when flags are omitted |
| `COORDINATIONHUB_COORDINATION_URL` | URL included in registration replies |
| `COORDINATIONHUB_HOUSEKEEPING`, `COORDINATIONHUB_HOUSEKEEPING_AGENTS_INTERVAL_S` | Toggle (`0`) or interval (default `30 s`) for background reaping |
| `COORDINATIONHUB_AGENTS_STALE_TIMEOUT_S` | Heartbeat age before marking agent stale (default `600 s`) |
| `COORDINATIONHUB_LOCK_WAIT_S`, `COORDINATIONHUB_MAX_WAIT_S` | Store lock wait cap (`30 s`) and blocking-wait call cap (`600 s`) |
| `COORDINATIONHUB_TOOLS`, `COORDINATIONHUB_DISABLE` | MCP tool-group overrides |
| `COORDINATIONHUB_EVENTS_MAX_AGE_S`, `COORDINATIONHUB_HOUSEKEEPING_EVENTS_INTERVAL_S` | Event retention (`604800 s`, `0` = keep all) and cleanup interval (`600 s`) |
| `COORDINATIONHUB_COMPACT_MIN_BYTES`, `COORDINATIONHUB_FSYNC` | Journal compaction threshold (`1048576`, `0` = off) and per-commit fsync (`1`) |
| `COORDINATIONHUB_MAX_CONNECTIONS` | HTTP concurrent connection limit (default `256`) |
| `COORDINATIONHUB_MAX_DESCRIPTION` / `COORDINATIONHUB_MAX_*` | Field length caps |
| `COORDINATIONHUB_SPAWN_TTL_SECONDS`, `COORDINATIONHUB_MAX_PENDING_SPAWNS` | Pending sub-agent spawn lifetime and cap |

### Build & Develop

```bash
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo run --release --example check_zero_deps
cargo run --release --example check_no_todos
cargo run --release --example check_no_legacy
cargo build --release --locked
cargo run --release --example bench -- target/release/coordinationhub
```

On Windows pass `target/release/coordinationhub.exe`. License: MIT.
