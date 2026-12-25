# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased] - 2026-12-26

### Added
- **Session Ratchet, Wave Barriers & Seam Handoffs (`src/wave_barrier.rs`, `src/seam_waves.rs`):** Added wave-level commit pauses, confined seam-handoff verification, real git-HEAD verification on `advance_head`, 5-state `health` in `ready --json`, per-call `project_root`, and compact-by-default MCP output.
- **Embedded `Velum v0.3.6` subset (`src/velum/`, 8 files, `stamp=3245656a...`):** Verified verbatim via `velum embed-check src/velum`.

### Security & Hardening (QA Passes #1/#2, Combined Suites #1/#2, Meta-Reviews #1/#2)
- **MCP Framing & Trusted Git (`src/mcp.rs`, `src/git_exec.rs`):** Retains `8 KiB` prefix on oversized (`>1 MB`) newline and bounded `Content-Length` frames to echo top-level primitive `"id"` in `-32600` (keeping fatal smuggling refusal above `MAX_SKIP_BODY`), rejects non-primitive `id` with `-32600` + `"id": null`, applies pure-Rust local-first Windows `core.autocrlf` (UTF-8 BOM, bare booleans, main-worktree `worktreeConfig`, bounded `File::take` reads) alongside trusted OS `git` and `GIT_*` scrubbing, and splits new integration tests strictly `<500` executable LOC (`298` tests).

## [1.8.0] - 2026-12-18

### Added
- `coordinationhub ready --json` now includes `tools` (`exposed`, `groups_on`, `groups_off` with one-line `enable` hints, `tools_off` for single tools hidden inside an enabled group, and `warnings` or `error` when relevant) and `commands` (the CLI commands that never depend on MCP tool groups), so callers can inspect the active surface directly instead of guessing from a version number.

### Changed
- `validate_wave` / `coordinationhub validate-wave`: an agent with an empty or omitted scope may write anywhere, so it now overlaps every other agent (reported with `scope: "**"`, listed in `unscoped`, never `"disjoint"`). Zero agents or a missing store now return `valid: false` with a `why_empty` explanation (CLI exit `1`). Explicit wave checks run without holding the store lock, and store-backed checks drop the lock before normalizing globs. Inputs are capped at 100 agents, 1,000 total globs, 1,024 chars per glob, and 200 returned conflicts (with `conflicts_total` when truncated).
- Lock keys now fold case on Windows and macOS even for files not yet created, matching scope and glob rules. On Windows, trailing dots/spaces and `\\?\` / `\\.\` prefixes normalize to the same lock key.
- `prune_notifications` preserves `seam.defect` events so pruning cannot reset a seam's reopen cap. `seam_defect` now errors without recording or spending a reopen when no root coordinator is registered to receive the signal.
- `register_agent` preserves an agent's existing `parent_id` when re-registered without `parent_id`, preventing a depth-2 agent from resetting its lineage depth by deregistering and re-registering.
- `coordinationhub gate` scope refusals now state the agent's declared scope and what to do next (work inside that scope or ask for it to be widened via `update_agent_status`) instead of repeating the path with "attempted to lock".
- Embedded core: replaced `src/sigillum_core.rs` with the verbatim Velum core subset `src/velum/crypto.rs` and `src/velum/stamp.rs` (pinned in `tests/velum_copy.rs`, verified by `velum embed-check`).

## [1.7.0] - 2026-12-13

Section 2 evolution: enforced write-gate scope checks, `--project-root` path anchoring, coordinator depth cap (`D0 -> D1 -> D2 -> STOP`), pre-wave static `write_set` disjointness (`validate_wave`), and typed cross-wave `SEAM_DEFECT_SIGNAL` alerts (`seam_defect`). Tests are in `tests/section2.rs`.

### Added
- `validate_wave` MCP tool (group `locks`, `readOnlyHint: true`, 64 MCP tools in total) and read-only `coordinationhub validate-wave [--agent AGENT=GLOB[,GLOB...]]... [--spec FILE] [--spec-json JSON] [--json]`: exact pairwise glob/prefix disjointness check across candidate wave write sets (or active scoped agents when `agents` is omitted), reporting every overlapping `{agent_a, scope_a, agent_b, scope_b}` pair.
- `seam_defect` MCP tool (group `seals`) and `coordinationhub seam-defect`: emits a typed Contract 8 `SEAM_DEFECT_SIGNAL` notifying root coordinator(s) with affected peers and suggested `plan_supersede` arguments while enforcing a hard per-`seam_id` reopen cap of `reopen_count <= 1` (`HALT_ESCALATE` on a second signal).
- Antigravity (AGY) hook support: `coordinationhub hook` accepts AGY payloads (`hookEventName`, `conversationId`, `toolCall`, `workspacePaths`) with the `agy` agent prefix, gates `PreInvocation` on `invocationNum == 0`, and fails open cleanly on malformed input.
- `GEMINI.md` fallback for MCP tool-group configuration: `serve-mcp` reads `AGENTS.md` first and falls back to `GEMINI.md` when `AGENTS.md` is absent.

### Changed
- `coordinationhub gate` (`src/gate.rs::decide`) now enforces `act_lock::scope_violation` (supporting prefixes and `*`/`?`/`**` globs) even without a prior `acquire_lock`, returning `{"allow":false,"reason":...,"scope_violation":{...}}` and exiting `1`.
- `util::normalize_path` now anchors relative lock and scope paths against `--project-root` rather than process CWD, and canonicalizes APFS casing on macOS with case-insensitive glob and scope matching on Windows and macOS.
- `register_agent` enforces `max_coordinator_depth: 2` (`D0 -> D1 -> D2 -> STOP`) and strict acyclicity when `parent_id` is supplied, rejecting depth > 2, self-parenting, cycles, and unregistered/dangling parent chains.
- `tools_version` is `1.7.0`.

## [1.6.1] - 2026-12-06

Published to npm and the MCP Registry. The binary behaves as in 1.6.0.

### Added
- npm packages: `@iron_adamant/coordinationhub`, a Node launcher (bin `coordinationhub`) with no dependencies, and five platform packages holding the release binary, `@iron_adamant/coordinationhub-linux-x64`, `-linux-arm64`, `-darwin-x64`, `-darwin-arm64` and `-windows-x64`, chosen through `optionalDependencies`. `npm install -g @iron_adamant/coordinationhub`, or `npx -y @iron_adamant/coordinationhub serve-mcp` in an MCP client's config.
- `server.json`: the MCP Registry entry `io.github.IronAdamant/coordinationhub`, run as `npx @iron_adamant/coordinationhub serve-mcp` over stdio. The launcher's `mcpName` equals it.
- The release workflow publishes the npm packages after the GitHub Release (an `NPM_TOKEN` secret npm accepts, else trusted publishing over OIDC; always `--provenance`), waits until npm serves the version, then publishes `server.json` with a pinned, signature-checked `mcp-publisher` (GitHub OIDC). A manual run (`workflow_dispatch` with a tag) repeats only those two jobs for an existing release.
- CI packs the six npm packages and runs the launcher against the release binary (`npm/pack-check.sh`) on every platform with an npm package. `tools_version` is `1.6.1`.

## [1.6.0] - 2026-12-06

A read-only `seals` command for Mem-Harness's hooks. Tests are in `tests/seals.rs`.

### Added
- `coordinationhub seals [--json] [--owner AGENT] [--state open|done|superseded] [--prefix P] [--limit N]`: the seals as `seal_ls` lists them. `--json` prints exactly the `seal_ls` reply for the same filters; without it, one line per seal (`<ref>  <state>  <owner>  <stamp>`, plus `  -> <replaced_by>` when superseded), then `N seals` (`1 seal`; `(more match; raise --limit)` when cut off) or `No seals`. With no store it prints `{"seals":[]}` or `No seals`, exits 0 and creates nothing. It writes nothing and registers no one; bad arguments exit 2 with the usage. `--storage-dir`, `--project-root` and `--namespace` (no effect) are accepted as for `gate` and `plan`. Mem-Harness calls `seals --json --owner <agent> --state done` (the hand-back check) and `seals --json --state open --limit 6` (the brief's open work).
- Like `gate` and `plan`, `seals` is dispatched before the argparse port, so the top-level help, the command lists and the goldens are unchanged (only the four `--version` lines say 1.6.0). `tools_version` is `1.6.0`.

### Compatibility
- Input other tools write may carry keys this version does not know. A `seal_put` or `seal_check` item key it does not know (a newer Mem-Harness feed) is ignored, as it was in 1.5.0; this is now pinned by a test. Ignoring one grants nothing: the owner is always the caller, nothing overrides the ownership, state, stamp or deliverable checks, and the key is not stored. Unknown top-level tool arguments were and are accepted the same way.

## [1.5.0] - 2026-12-06

Seals and plan state, for the Mem-Harness wiring of Sigillum stamps (Sigillum `docs/WIRING.md`, "CoordinationHub: group `seals`"). Every tool keeps working alone; nothing here needs another tool installed. Tests are in `tests/seals.rs` and `tests/sigillum_copy.rs`.

### Added
- A new eighth tool group, `seals`, on by default, with six tools (62 MCP tools in all):
  - `seal_put` records where a piece of work lives (`ref`, `<tool>:<reference>` such as `file:src/x.rs` or `libellus:main/q1`), its Sigillum stamp, its owner and its state (`open`, `done`, `superseded`), several at once and all or nothing. Only the owner, an ancestor of the owner in the hub's lineage, or a root agent may change a seal; `expect` makes it compare-and-set. `done` needs `delivers` (`<ref>@<stamp>`), and each `file:` deliverable is hashed and must match. `plan:` refs are kept by the plan tools only.
  - `seal_check` answers `current`, `stale` (with the current stamp and who changed it), `superseded` (with `replaced_by`) or `unknown` per ref; a `file:` ref without a stamp is hashed by the hub, and a `done` seal lists `delivers_changed`.
  - `seal_ls` lists seals by owner, state or ref prefix, newest first (200 by default, `more` when there are more).
  - `plan_set` (objective, next step), `plan_supersede` (an area of project-relative globs marked paused, with `replaced_by` and `reason`, or lifted) and `plan_get`, whose `plan_stamp` is the `sha256-c1` stamp of the canonical plan text. Only root agents (registered, no parent) may change the plan; `expect` takes a plan stamp.
- The gate: `acquire_lock` refuses a path under a superseded area, even with `force`, with `{"acquired": false, "superseded", "replaced_by", "reason", "error": "paused: do not resume; replaced by <ref> (<reason>)"}` (a list call reports such paths under `superseded`; `retry` stops at once). So the `PreToolUse` hook denies those writes, with that sentence.
- `coordinationhub gate PATH --agent-id AGENT [--json]`: may this agent write this file now? Exit 0 allow, 1 deny with the reason (`{"allow": false, "reason", "superseded"?, "locked_by"?}`), 2 on an error. It changes nothing: no lock, no agent, no store. Bad arguments exit 2 with the usage and the problem.
- `coordinationhub plan [--json]`: the plan as `plan_get` gives it (`--json`), or a short readable form (objective, next step, each superseded area with its paths, `replaced_by` and reason, then the plan stamp). Read-only; with no store it prints the empty plan and exits 0. Mem-Harness's SessionStart hook reads it for the brief.
- `gate` and `plan` are dispatched before the argparse port, as `hook` and `ready` are, so the top-level help, the command lists and the argparse goldens are unchanged (only the four `--version` lines say 1.5.0).
- A journal table `seals`, keyed by `ref`, carried through commits, reloads and compaction. Older journals read as before.
- `src/sigillum_core.rs`, Sigillum 0.2.0's core copied verbatim. `tests/sigillum_copy.rs` checks it is a released copy (`tests/sigillum/core-stamps.txt`) and runs Sigillum's conformance vectors (`tests/sigillum/vectors.json`).

### Changed
- The hook's private SHA-256 is gone; session names are hashed with the embedded core. Names are unchanged (pinned in `tests/seals.rs`).
- The hook also locks before `MultiEdit` and `NotebookEdit` (whose path is `notebook_path`) and notifies and releases after them, and `init` writes the matcher `Write|Edit|MultiEdit|NotebookEdit`.
- `tools/list` marks `seal_check`, `seal_ls` and `plan_get` read-only (18 tools); `seal_put`, `plan_set` and `plan_supersede` count as their caller's heartbeat. `tools_version` is `1.5.0`.

## [1.4.1] - 2026-11-29

The old Python program is gone from this repository. The binary behaves exactly as 1.4.0; only its version number changed.

### Removed

- Everything that fetched, installed, ran or compared against the Python 0.8.0 program: the CI jobs "parity harness" and "python-legacy still runs", the Python steps of `benchmark-gate`, `examples/parity.rs` and `PARITY.md`, and the ports of the 0.8.0 documentation scripts (`examples/gen_docs.rs`, `examples/propose_stale_phrases.rs`, `examples/update_dispatch_floor.rs`, `examples/pyport/`), which read only the Python tree. No document points at its tag any more. The Python releases on PyPI are frozen and unsupported.
- `mcp::legacy_tool_names`, a public library function nothing called since 1.0.0.

### What still guards behaviour and speed

- Behaviour: the 31 recorded command-line goldens in `tests/argparse_goldens.rs` (the answers the command line has always given) and the rest of `cargo test`, on six platforms. What is lost is the live reply-by-reply comparison of every MCP tool and CLI command with 0.8.0; the tests named in `MIGRATION.md` still cover each deliberate difference.
- Speed: `benchmark-gate` now starts only this binary and fails a row that takes longer than three times 1.4.0's figure plus 0.02 s (`examples/bench_baseline.txt`, recorded by CI on `ubuntu-latest`). It no longer checks "faster than Python".
- New: `check_no_legacy` (in CI on every system, and `tests/no_legacy.rs`) fails when a workflow, test, example or script fetches, installs or starts the old program, or a guide names its tag.

## [1.4.0] - 2026-11-29

From a field report: with a git worktree per agent the locks never mattered, yet two agents sat stuck for eight hours unseen and a session restart lost four final reports. Tests are in `tests/round6.rs`.

### Added
- `hand_back` (agent_id, summary, files, to) writes an agent's final report to the store in one call; `get_hand_backs` lists the ones nobody has read, with their text, after a restart. `acknowledge_handoff` marks a hand-back read and any agent may do it (a restarted lead is not the agent it was addressed to). `status` shows `hand_backs_waiting`. Both tools are in the `messages` group; `get-handoffs` shows `summary` and `files` for them.
- `coordinationhub ready [--json]`: always ready, one line of facts: `3 agents, 1 quiet for 42 min, 0 locks, 2 hand-backs waiting`.
- The server instructions always say when the hub applies (locks only when agents share a working tree; heartbeat and hand-back always).
- `tools/list` marks the 15 tools that never write with `annotations.readOnlyHint` (`engine::READ_ONLY_TOOLS`; the exact set is pinned in `tests/round6.rs`). A tool with any write mode is not marked (`who`, `get_notifications`, `manage_*`); the last-seen stamp a named caller gets does not count as a write.
- An error that would name a tool switched off in this session is cut before that clause.
- With `MEM_HARNESS_TOOL_PREFIX` set, tool names in hints, errors and descriptions carry the prefix; a hint that names a tool switched off in this session is left out.

### Changed
- Any call that carries the agent's own `agent_id` (locks, messages, notifications, handoffs, `who`, `hand_back` and the like) counts as that agent's heartbeat and revives an agent the reaper stopped. Locks are still renewed only by `heartbeat`.
- `status` and `list_agents` lead with `quiet`: the agents with no call for `stale_timeout` (600 s), most quiet first, as `{agent_id, quiet_for_s, quiet_for: "no call for 42 min"}`. `who` adds `quiet_for` to such agents.
- The command `heartbeat <agent>` registers the agent when it is unknown and prints one line.
- Descriptions of `heartbeat`, `status`, `list_agents`, `acquire_lock`, `register_agent` and `acknowledge_handoff` say when each matters.

Fewer calls per agent turn. `MIGRATION.md` (Changed in 1.4.0) lists each difference from 0.8.0; `tests/lock_batches.rs` has a test for each.

### Added: lock lists and restart fields
- `acquire_lock` and `release_lock` take a list of paths in `document_path` (at most 500). A list is locked in one transaction, all or nothing: if any path is held, none is taken and every holder is named. `best_effort: true` takes the free paths and reports the rest. One path keeps the 0.8.0 reply
- `acquire-lock` and `release-lock` take several paths before the agent (`acquire-lock a.rs b.rs agent`), and `acquire-lock --best-effort`
- `register_agent` (and `register`) returns the agent's own live locks (`held_locks`) and its unread messages (`unread_messages`, and the newest 10 in `messages`), so an agent that restarts needs no further calls. The fields appear only when not empty

## [1.3.0] - 2026-11-15

From a line-by-line audit of 1.2.0. `MIGRATION.md` lists each difference from 0.8.0.

Part A: wire, security and storage; `tests/wire_storage.rs` and `tests/http_security.rs` have a test for each.
Part B: locks, hooks, CLI output and tests; `tests/locks_hooks_cli.rs` has a test for each.
Part C: documents, release tooling and clippy; the tool's behaviour does not change.

### Security
- The HTTP auth token comes from the operating system's random generator on every platform, and `serve` / `serve-sse` do not start without it; on Windows 1.0 to 1.2 used the clock (a timestamp followed by sixteen zeros). Tokens are compared in constant time
- The dashboard page no longer contains the token (it was in a `<meta>` tag that `GET /` served without credentials). `serve-sse` prints and opens `http://host:port/#token=<token>`; the page reads the fragment, keeps the token for the tab and sends it as a bearer header
- HTTP requests must name the server in `Host` (`421` otherwise), must not carry another site's `Origin` (`403`), and `POST /call` must be `application/json` (`415`): another web page or a DNS name pointed at 127.0.0.1 can no longer use the hub
- `--no-auth` with a non-loopback `--host` is refused; a non-loopback `--host` with auth prints a warning
- A request nested 100,000 deep no longer overflows the stack and kills `serve-mcp` or `serve-sse`: nesting is limited to 128 levels
- At most 256 HTTP connections are served at once (`COORDINATIONHUB_MAX_CONNECTIONS`), then `503`
- An MCP `Content-Length` frame is capped at 1,000,000 bytes instead of allocating whatever the header says
- `~/.coordinationhub/dashboard.log`, which holds the token, is created with mode 0600 on Unix and an existing file is set to it

### Fixed
- Region locks are inclusive and 1-based (10-20 and 20-30 conflict on line 20); a region with one end, a start after its end or a line below 1 is refused with the field and the rule, in every lock tool and the CLI
- Two subagents of one type started by the hook get their own agents (`<session>.<type>.<n>`); a `SubagentStop` deregisters only its own, and a subagent's write never registers a root agent named by its raw id
- The lock-denied hook message names the holder and the expiry and says what to do; it no longer suggests `release-lock` on another agent's lock
- Subagent prompts and descriptions are redacted before they are stored; hex tokens are redacted in any case
- `descendants_status` follows re-parented agents
- A failed local-time conversion falls back to a UTC stamp instead of printing garbage
- `agent-tree`, `watch`, `dashboard`, `agent-status`, `load-spec` and `dead-letter-queue` print their data; `list_dead_letter` rows carry `dead_letter_at` and the other failure fields
- `load-spec`, `validate-spec` and `doctor` exit 1 on failure
- `watch` writes no escape codes to a pipe or with `NO_COLOR`
- `check_zero_deps` also refuses target-specific, workspace and underscore-spelled dependency tables and a `package.build` script
- A number that is not finite can no longer reach the journal: `"ttl": 1e400` made 1.2.0 write `Infinity`, after which every command failed with `unexpected JSON byte I`. Such numbers are refused (MCP, HTTP and the CLI's `--ttl inf`), every number in a tool call must lie between -1e15 and 1e15, and replies never contain `NaN` or `Infinity`
- A store 1.2.0 damaged that way opens with no hand edit: the rows get finite values and the journal is rewritten once
- An incomplete or unparseable last journal record (a write that did not finish) is cut off and kept in `coordination.jsonl.<UTC time>.torn` instead of failing every command; no record is ever appended onto a partial line. A bad record in the middle is an error naming the line and the recovery step
- JSON is read strictly: `01`, `1.`, `-.5`, raw control characters in strings, trailing bytes and duplicate object keys (named in the error) are refused
- MCP `Content-Length` frames with more than one header line work; a bad frame or bytes that are not UTF-8 get a JSON-RPC error instead of ending the server
- HTTP requests are read as bytes to their exact `Content-Length`: a body with a blank line in it is no longer cut, a character split across packets is no longer corrupted, and the body is parsed once
- The dashboard shows data while auth is on (it sent no token before), keeps its `<!DOCTYPE html>`, and shows a banner with the time of the last update when the server is unreachable or the data is stale
- The browser opener's child process is waited for
- What an older version stored stays readable: a message payload 1.2.0 stored with a repeated key or 300 levels of nesting is returned (last key wins, up to 320 levels) instead of `null`; one that cannot be shown as JSON comes back as its stored text with `payload_unreadable`
- `doctor` reads the journal with the store's reader under the store's lock: it no longer fails a store the hub opens and repairs, and says what the next command will mend
- A complete final journal line that is not a record goes to a `.unreadable` file and is reported as that, not as an unfinished write
- A whole final record without a line feed is applied exactly once, also when the line feed cannot be written at first
- An HTTP request head with bare line feeds is answered `400` at once instead of holding its connection until the deadline

### Changed
- `register_agent` refuses IDs over 256 characters or with control characters or line breaks
- `scan_project` tracks `.rs` by default, skips `target` and does not follow directory symlinks
- `load_coordination_spec` reads at most 1 MiB, `run_assessment` suites at most 16 MiB
- `init` keeps a differing hooks file as `hooks.json.bak`
- `--replica` and `--force-refresh` help says they have no effect; tool descriptions no longer mention SQLite, WAL or Python
- `get_agent_status` adds `locks` with each lock's type, region and expiry
- `tests/surface.rs` checks every reply instead of discarding it
- CI workflows run with `contents: read` and pin third-party actions to commit SHAs
- Hub events, change notifications and claim events older than seven days (`COORDINATIONHUB_EVENTS_MAX_AGE_S`) are dropped by housekeeping and by calls on a large journal; each agent's last lifecycle event and open lock-lapse warnings are kept
- A journal over 1 MiB (`COORDINATIONHUB_COMPACT_MIN_BYTES`) with more than twice as many records as live rows is rewritten as a snapshot; other servers and processes on the store reload on their next call. A 1.2.0 process sharing the store may not (see `MIGRATION.md`)
- `/events` builds the dashboard only when the store has changed and sends a keepalive every 2 s instead of every 0.2 s
- HTTP errors: `411` without `Content-Length`, `431` for oversized headers, `501` for `Transfer-Encoding`; `Invalid JSON` says why
- An HTTP request head must be complete within 5 seconds of connecting and a body within 30 seconds after that (`408`), so sockets that send nothing cannot hold the connection slots
- Dashboard page: text contrast at least 4.5:1, fonts at least 12 px, labelled zoom buttons, a `main` landmark
- `tools_version` is `1.3.0`
- Tests bind port 0 instead of fixed ports

### Added
- `COORDINATIONHUB_FSYNC=1` syncs the journal after each commit (off by default; the README explains the trade-off)
- `doctor` lists torn records that were cut off the journal (`journal_tail`)

### Known limits
- Compaction counts retained events as live rows, so a very busy store still grows within the seven-day window
- The lock file grows before the compaction's rename, so a failed rename makes other processes reload once
- Linux needs glibc 2.25 or newer (or musl 1.1.20) for `getrandom`

### Documented
- README: CLI exit codes; a quiet (reaped) agent keeps its locks until their TTL runs out
- README: the store (strict JSON, torn records, retention, compaction, durability) and the HTTP server (where the token is and who can read it, status codes)
- `AGENTS.md` is rewritten for the Rust tree (it described the Python package, SQLite, WAL and pytest): module map, how the store works, the checks a pull request must pass, the hard rules, and tool groups with the single-agent setting `coordinationhub: tools core` (also in README, which suggested `tools tasks`). `CLAUDE.md` points to it. `tests/doc_paths.rs` fails when `AGENTS.md`, `CLAUDE.md` or `COMPLETE_PROJECT_DOCUMENTATION.md` names a path that is not in the tree
- Tool counts: 54 MCP tools, the 53 schemas in `assets/tools.json` plus `who` (`COMPLETE_PROJECT_DOCUMENTATION.md` said 50)
- `SECURITY_FIXES.md` lists the 1.3.0 security and storage fixes with the Rust file for each; the 0.8.0 audit stays as history
- `RELEASING.md` and `scripts/release.sh` describe the real release: bump the version (every place is listed), merge, tag `vX.Y.Z` on main, and `release.yml` builds and publishes. The script checks the tree and prints the tag command; it no longer runs pytest, edits a Python file, tags or pushes. `scripts/hooks/pre-commit` runs the std-only checks instead of the Python doc generator

### Removed
- Files generated from the Python tree: `docs/wiki/` (90 files), `wiki-local/` (3), `journal/` (2), `library.md`, `file_health.json`, `file_health.md`, `pending_updates.md`, `monitored_paths.txt`, `exclude_patterns.txt`; and `scripts/check_stale_drift.sh`, which ran the Python-tree doc tools on this tree. They remain at the tag `pre-rust-python-legacy`
- `IMPLEMENTATION_PLAN_HA_SPAWNER.md`: the coordinator lease and the spawn registry it planned are in the Rust tree; its read-replica stage is not needed (every process reads the journal; `--replica` has no effect)
- `coordination_spec.yaml` and `coordination_spec.json` at the root: nothing read them (the YAML hid the JSON, and YAML is not read)

### Build
- `cargo clippy --all-targets -- -D warnings` is clean on Rust 1.83 and runs in CI on Linux, macOS and Windows (34 warnings fixed without changing a reply)

## [1.2.0] - 2026-11-11

From a large Rust workspace (about fifteen lane reports). `MIGRATION.md` lists each difference from 0.8.0; `tests/m5_fixes.rs` has a test for each.

### Added
- `heartbeat` renews the caller's locks that have less than half their TTL left, and reports `locks_renewed`, `locks_expiring` (TTL shorter than the next heartbeat) and `locks_expired` (ran out before a heartbeat could renew them)
- `get_notifications` with `agent_id` reports that agent's `locks_expiring` (under half their TTL) and `locks_expired`
- `list_agents` names the agents it hides for being quiet (`stale_hidden`, with a `hint`)
- Every wait is capped at 600 s and replies `wait_capped_s` when the asked timeout was longer; `COORDINATIONHUB_MAX_WAIT_S` sets a lower cap
- MCP `notifications/cancelled` stops a running wait, which then sends no response
- `COORDINATIONHUB_LOCK_WAIT_S` (default 30): how long a call waits for the store's file lock before failing with `store busy`
- Tool descriptions say when to use each tool

### Changed
- `release_lock` and `refresh_lock` of a lock whose TTL ran out answer `reason: "expired"` with `expired_at`, the current holder (`locked_by`) if another agent took the file, and an `error` sentence; 1.1 answered `not_locked` or `not_owner`, or released the dead row as if it were held
- `deregister_agent` counts only live locks in `locks_released` and lists lapsed ones in `locks_expired`; `admin_locks` `release_by_agent` likewise (`released`, `expired`)
- A heartbeat from an agent the reaper marked stopped makes it active again (`revived: true`) instead of answering `agent_stopped`; a deregistered agent still gets `agent_stopped`
- Waiting calls run on their own thread and engine in `serve-mcp` and `serve`, so a long poll no longer holds up other agents' calls
- `tools_version` is `1.2.0`
- CI, `parity` and `bench` read Python 0.8.0 from the `pre-rust-python-legacy` tag; the `python-legacy` branch is gone from GitHub

### Fixed
- Lock lapses were silent: the reaper deleted expired locks without a trace, so a lane learned of it only from a puzzling release reply. Each expiry is now recorded (`lock.expired` event) and reported to its holder
- `heartbeat`, `update_task_status` and other calls could hang until the client's 1800 s idle timeout behind another agent's long poll on the same server, because the stdio server answered one call at a time
- `list_agents` returned `[]` while lanes worked: after 600 s without a heartbeat (a long build) the reaper marked each lane stopped, and every later heartbeat was refused
- A call that failed to read the journal kept the store's file lock until that server's next call, stalling every other process; the lock is released at once. The file lock wait is bounded, and the Windows lock call passes a full `OVERLAPPED`

## [1.1.1] - 2026-11-05

From a live test on a large Rust workspace (B12).

### Fixed
- `deregister_agent` releases the coordinator lease its agent holds (`lease_released: true`), as 0.8.0 does. It matched the lease name `coordinator` instead of the stored `COORDINATOR_LEADER`, so the lease stayed held until its TTL ran out
- An expired coordinator lease has no holder: `manage_leases` `get`, `get-leader`, `leader-status` and `ha-dashboard` show no leader, and `refresh` of an expired lease is refused with a pointer to `acquire_coordinator_lease`. 0.8.0 showed a lapsed leader indefinitely (see `MIGRATION.md`)

## [1.1.0] - 2026-11-05

Changes for agents, from a multi-agent run on one store. `MIGRATION.md` lists each difference from 0.8.0.

### Added
- `acknowledge_handoff`, `complete_handoff` and `cancel_handoff` MCP tools (54 tools). The `wait_for_handoff` modes still work
- `assign_task` `force` argument and CLI `assign-task --force` to reassign on purpose
- `get_available_tasks` `unassigned_only` argument: only tasks an idle agent can claim
- `coordinationhub --version` / `-V`

### Changed
- `assign_task` refuses a task another agent holds, in one step under the store lock, so concurrent claims have exactly one winner; the refusal names the holder and the next step. The CLI exits 4 when refused and 3 for a missing task
- MCP tool replies are compact JSON with UTF-8 text: 23% fewer reply bytes on the 39-call multi-agent run
- `manage_leases` action `get` no longer needs `agent_id`
- An unknown tool name gets up to three close matches instead of the whole tool list
- `tools_version` is `1.1.0`

### Fixed
- The release workflow publishes without a checkout (`gh release --repo`) and replaces the assets of an existing release

## [1.0.0] - 2026-11-05

Rust rewrite of the Python 0.8.0 program. The Python tree remains on `python-legacy`.

### Added
- Stdio MCP server, HTTP dashboard server, and CLI, with no Cargo crates
- Every 0.8.0 CLI command and flag, parsed like Python 3.12's argparse (prefixes, typed and choice errors, help wrapped to the terminal), plus `init --monitor-skill`, the `serve-sse` browser launch and `auto-start-dashboard`
- Parity harness and benchmark gate as std-only examples (`examples/parity.rs`, `examples/bench.rs`), with `check_zero_deps` and `check_no_todos`; `gen_docs`, `propose_stale_phrases` and `update_dispatch_floor` are ported the same way
- `who` for a compact picture plus claim, handoff, and release of a work area
- `COORDINATIONHUB_TOOLS` / `COORDINATIONHUB_DISABLE` to switch MCP tool groups off (default surface unchanged)
- Release workflow that builds linux x64, linux arm64, macOS x64, macOS arm64, and Windows x64, with `SHA256SUMS`

### Changed
- On-disk state is `coordination.jsonl` instead of `coordination.db`. See `MIGRATION.md`.
- Where 0.8.0 crashed, hid a tool error, or printed the wrong result, the working result is returned; `MIGRATION.md` lists each case.

## [0.8.0] - 2026-06-11

**Final release.** Development is paused — see the README retrospective.

### Added
- `LICENSE` file (MIT — was declared in metadata but never shipped)
- PEP 639 license metadata (`License-Expression: MIT` in wheel METADATA)
- Python 3.13 and 3.14 support: CI test matrix + trove classifiers
- Project `CLAUDE.md`; per-file wiki entries for all source modules under `docs/wiki/`

### Changed
- `typing.Callable` → `collections.abc.Callable` across the package (PEP 585)
- README: project retrospective notes (Grok's and Claude's)
- `scripts/release.sh`: version bump now edits only the `__version__` line instead of overwriting `coordinationhub/__init__.py` (which would have destroyed the package's re-exports)

### Removed
- Cursor and Kimi CLI hook adapters (`hooks/cursor.py`, `hooks/kimi_cli.py`) and their tests
- `~/.claude/settings.json` auto-install in `coordinationhub init` — hooks are now written only to the vendor-neutral `~/.coordinationhub/hooks.json`; `--auto-dashboard` is a deprecated no-op
- Spawn-source vocabulary reduced to `external` / `stdio_adapter` / `cc`

## [0.7.12] - 2026-05-15

### Changed
- Consolidated release automation into a single robust `release.yml` workflow
- Added `scripts/release.sh` helper script for one-command releases
- Made GitHub Release creation idempotent
- Added support for manual `workflow_dispatch` releases

### Removed
- Deprecated separate `publish.yml` workflow (all logic now in `release.yml`)

## [0.7.11] - 2026-05-15

### Fixed
- Trusted Publisher configuration for reliable PyPI publishing

## [0.7.10] - 2026-05-15

### Added
- Combined GitHub Release + PyPI publishing workflow

[Unreleased]: https://github.com/IronAdamant/coordinationhub/compare/v1.1.1...HEAD
[1.1.1]: https://github.com/IronAdamant/coordinationhub/compare/v1.1.0...v1.1.1
[1.1.0]: https://github.com/IronAdamant/coordinationhub/compare/v1.0.0...v1.1.0
[1.0.0]: https://github.com/IronAdamant/coordinationhub/compare/v0.8.0...v1.0.0
[0.8.0]: https://github.com/IronAdamant/coordinationhub/compare/v0.7.12...v0.8.0
[0.7.12]: https://github.com/IronAdamant/coordinationhub/compare/v0.7.11...v0.7.12
[0.7.11]: https://github.com/IronAdamant/coordinationhub/compare/v0.7.10...v0.7.11
[0.7.10]: https://github.com/IronAdamant/coordinationhub/compare/v0.7.9...v0.7.10
