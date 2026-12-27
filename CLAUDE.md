# Project Instructions for AI Agents

This file provides instructions and context for AI coding agents working on this project.

<!-- BEGIN BEADS INTEGRATION v:1 profile:minimal hash:1105d646 -->
## Beads Issue Tracker

This project uses **bd (beads)** for issue tracking. Run `bd prime` to see full workflow context and commands.

### Quick Reference

```bash
bd ready              # Find available work
bd show <id>          # View issue details
bd update <id> --claim  # Claim work
bd close <id>         # Complete work
```

### Rules

- Use `bd` for ALL task tracking — do NOT use TodoWrite, TaskCreate, or markdown TODO lists
- Run `bd prime` for detailed command reference and session close protocol
- Use `bd remember` for persistent knowledge — do NOT use MEMORY.md files

**Architecture in one line:** issues live in a local Dolt DB; sync uses `refs/dolt/data` on your git remote; `.beads/issues.jsonl` is a passive export. See https://github.com/gastownhall/beads/blob/main/docs/core-concepts/sync-concepts.md for details and anti-patterns.

## Agent Context Profiles

The managed Beads block is task-tracking guidance, not permission to override repository, user, or orchestrator instructions.

- **Conservative (default)**: Use `bd` for task tracking. Do not run git commits, git pushes, or Dolt remote sync unless explicitly asked. At handoff, report changed files, validation, and suggested next commands.
- **Minimal**: Keep tool instruction files as pointers to `bd prime`; use the same conservative git policy unless active instructions say otherwise.
- **Team-maintainer**: Only when the repository explicitly opts in, agents may close beads, run quality gates, commit, and push as part of session close. A current "do not commit" or "do not push" instruction still wins.

## Session Completion

This protocol applies when ending a Beads implementation workflow. It is subordinate to explicit user, repository, and orchestrator instructions.

1. **File issues for remaining work** - Create beads for anything that needs follow-up
2. **Run quality gates** (if code changed) - Tests, linters, builds
3. **Update issue status** - Close finished work, update in-progress items
4. **Handle git/sync by active profile**:
   ```bash
   # Conservative/minimal/default: report status and proposed commands; wait for approval.
   git status

   # Team-maintainer opt-in only, unless current instructions forbid it:
   git pull --rebase
   git push
   git status
   ```
5. **Hand off** - Summarize changes, validation, issue status, and any blocked sync/commit/push step

**Critical rules:**
- Explicit user or orchestrator instructions override this Beads block.
- Do not commit or push without clear authority from the active profile or the current user request.
- If a required sync or push is blocked, stop and report the exact command and error.
<!-- END BEADS INTEGRATION -->


## Build & Test

```bash
just lint && uv run pytest tests/unit -q      # Python gates
cd ui && npx vitest run && cd .. && just ui-check   # UI gates
just e2e                                      # Playwright on the fixture PromQL source (no VM, no podman)
just test-integration                         # -m integration: VictoriaMetrics containers (testcontainers; CI-required)
just test-network                             # -m network: public-internet sources (CI: non-blocking)
just test-calibration                         # -m calibration: statistical rates over many seeds
just rust-check                               # rust/ crates: fmt, clippy -D warnings, tests (in just ci)
```

DuckDB is linked from its official static libraries, never compiled. Before a bare `cargo`
command in a fresh checkout or worktree, run `just duckdb-lib` (`scripts/duckdb-lib --link`):
it fetches the sha256-pinned library once per machine into `~/.cache/telemetry-nerd/duckdb` and
points `rust/.duckdb/lib` (`DUCKDB_LIB_DIR` in `.cargo/config.toml`) at it. The `just` recipes do
it themselves.

`-m calibration` marks Monte Carlo checks of a statistical rate (false alarms, interval coverage,
power) over many seeds. They are deselected by default (not in `just ci`); GitHub runs them when a
push or PR touches model/statistics code (`src/telemetry_nerd/analysis`, the `tests/unit/*_sim.py`
simulators, `uv.lock`, a module holding a calibration test) and on release (not nightly). Run
`just test-calibration` before submitting a change to the statistics. A test that checks a
behaviour and a rate keeps a one-or-few-seed behaviour test per commit; only the many-seed sweep
is marked. Never loosen a calibration bound to make a change pass.

Releases: run the **Release** workflow (Actions, `version` input); never push `v*` tags by hand.
See `docs/release.md`.

The daemon is the Rust binary (`rust/`, `just daemon` builds `rust/target/release/telemetry-nerd`);
the Python package is its compute worker (`telemetry-nerd-compute`). Black-box, golden
(`just golden-check`), integration and e2e tests drive the binary (`TN_TEST_DAEMON` overrides);
build it before running them.

Unit tests and e2e never depend on an external VictoriaMetrics (e2e reads
`src/telemetry_nerd/devtools/promfixture`; specs import their own series into it). Only
`tests/integration` uses real backends (containers or the public internet).

On rootless Podman/applehv (macOS), `just test-integration` needs two env vars: Ryuk's
cleanup-sidecar container fails to start (socket-mount volume rejected) unless
`TESTCONTAINERS_RYUK_DISABLED=true`, and `DOCKER_HOST` must point at the podman machine's API
socket:
```bash
export TESTCONTAINERS_RYUK_DISABLED=true
export DOCKER_HOST="unix://$(podman machine inspect --format '{{.ConnectionInfo.PodmanSocket.Path}}')"
```

## Architecture Overview

_Add a brief overview of your project architecture_

## Conventions & Patterns

- Vocabulary for time intervals and recurring terms (series interval, query window, query step,
  display bucket, time range, ...): `docs/glossary.md`. Specs, skills, tool descriptions and panel
  text use it; JSON keys and code identifiers keep their names.

- Hosted on a sweatshop assembly line (`docs/line.md`): `just ci` is the required check and runs in
  the `Dockerfile.line` image; `justfile`, `Dockerfile.line`, `.github/**` and
  `scripts/check_version.py` are gemba-gated (a maker cannot change them). Integration tests stay
  GitHub-only. Every dependency or Playwright bump needs a `just line-image` rebuild on the line host.

_Add your project-specific conventions here_
