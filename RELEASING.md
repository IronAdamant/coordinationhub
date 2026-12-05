# Releasing CoordinationHub

A release is a `vX.Y.Z` tag on `main`. Pushing the tag runs `.github/workflows/release.yml`, which builds the binaries, publishes the GitHub Release, publishes the npm packages and lists the server in the MCP Registry. No token is stored in the repository: the GitHub Release uses the run's own `GITHUB_TOKEN`, npm uses trusted publishing (OIDC) and the MCP Registry uses GitHub OIDC. An optional `NPM_TOKEN` repository secret is used instead of OIDC only while npm accepts it.

## 1. Bump the version in a pull request

The version lives in these places; all of them must say X.Y.Z:

| Where | What |
| --- | --- |
| `Cargo.toml` | `version = "X.Y.Z"` under `[package]` |
| `Cargo.lock` | the `coordinationhub` package's `version`; run `cargo build` after editing `Cargo.toml` and commit the result |
| `assets/tools.json` | `"tools_version": "X.Y.Z"` (the HTTP `/health` and `/tools` replies show it) |
| `src/validate.rs` | the `tools_version` fallback in `load_schema` |
| `tests/argparse_goldens.rs` | the four `coordinationhub X.Y.Z` lines of the `--version` cases |
| `server.json` | `version` and `packages[0].version` |
| `npm/coordinationhub/package.json` | `version` and the five `optionalDependencies` |
| `npm/coordinationhub-*/package.json` | `version` in each of the five platform packages |
| `CHANGELOG.md` | a `## [X.Y.Z] - YYYY-MM-DD` section |

`--version` itself prints `env!("CARGO_PKG_VERSION")` (`src/lib.rs`), so it follows `Cargo.toml`. Update `README.md`, `MIGRATION.md` and `LLM_Development.md` in the same pull request when the release changes behaviour.

Merge the pull request only when every CI job is green: tests on six platforms, the npm pack check (`npm/pack-check.sh`, on the five with an npm package), clippy, `check_zero_deps`, `check_no_todos`, `check_no_legacy`, and `benchmark-gate`.

## 2. Check the tree

On an up-to-date `main`:

```bash
git checkout main && git pull
scripts/release.sh X.Y.Z
```

The script checks that the tag is new, that `main` is clean and equal to `origin/main`, that `Cargo.toml`, `Cargo.lock`, `assets/tools.json`, `src/validate.rs`, `CHANGELOG.md`, `server.json` and the six `npm/*/package.json` all say X.Y.Z, and runs `cargo test`, clippy, `check_zero_deps` and `check_no_todos` (skip those with `--skip-checks` when CI has just run them on the same commit). It prints the tag command. It does not commit, tag, push or publish anything.

## 3. Tag and push

```bash
git tag -a vX.Y.Z -m "CoordinationHub X.Y.Z" && git push origin vX.Y.Z
```

The Release workflow then:

1. fails unless the tag equals `v` plus the `Cargo.toml` version;
2. builds release binaries for Linux x64 and arm64, macOS x64 and arm64, and Windows x64 on Rust 1.83.0, each packed as a `.tar.gz`;
3. writes `SHA256SUMS` and checks it;
4. creates the GitHub Release for the tag with the archives and `SHA256SUMS`, or replaces the assets of one that already exists (a rerun);
5. `npm`: unpacks each archive into its platform package (`coordinationhub-macos-*` into `npm/coordinationhub-darwin-*`), publishes the five platform packages, then the launcher `@iron_adamant/coordinationhub` with its `optionalDependencies` set to X.Y.Z, all `--access public --provenance`. A version already on npm is skipped, so a rerun is safe. Auth: `NPM_TOKEN` if the secret is set and `npm whoami` accepts it, otherwise trusted publishing (each of the six packages trusts repository `IronAdamant/coordinationhub`, workflow `release.yml`; a rejected token is dropped with a warning so it cannot override OIDC). Delete a stale `NPM_TOKEN`;
6. `mcp-registry`: checks that `server.json` says X.Y.Z, waits (up to 30 minutes) until npm serves `@iron_adamant/coordinationhub@X.Y.Z`, downloads the pinned `mcp-publisher` (`MCP_PUBLISHER_VERSION`) and checks its cosign signature, logs in with GitHub OIDC (which grants the `io.github.IronAdamant/*` namespace) and publishes `server.json`. The registry checks that the launcher's `mcpName` equals `server.json`'s `name`.

Do not push a tag from a pull request branch. To redo a failed run, rerun the workflow from the Actions tab; moving a published tag is a last resort. To publish an existing GitHub Release to npm and the MCP Registry again (say after the npm or registry job failed), run Release by hand (`workflow_dispatch`) with the tag: it runs only those two jobs, from the tag's own `npm/` and `server.json`, on the assets downloaded from that release and checked against its `SHA256SUMS`.
