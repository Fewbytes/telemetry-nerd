# Releasing

Releases are cut by the **Release** workflow (`.github/workflows/release.yml`). Never push `v*`
tags by hand: a tag must imply that everything passed.

A release that changes how people install, run or upgrade gets an upgrade note
(`docs/upgrading-<major.minor>.md`, e.g. `docs/upgrading-0.3.md`); after the workflow, put its
link at the top of the GitHub release notes (`gh release edit vX.Y.Z --notes-file ...`).

## Dry run

Before a release that changes the build (a new target, the toolchain, the image), run the whole
workflow without publishing: `gh workflow run release.yml -f version=X.Y.Z -f dry_run=true` (any
version, any commit on master). It runs `ci` and `stress`, the wheel, every binary target (with
smoke tests), the release commit with its pins and npm lock, `npm publish --dry-run` and both
images on both arches, and skips the tag push, the build attestations, the npm publish, the image
push and the GitHub release. The binaries and the wheel are left as run artifacts.

## Procedure

1. Between releases master carries the next version with a `-dev` suffix (`0.1.2-dev`), so an
   installed plugin shows whether it is a master snapshot or a release. To release, drop the
   suffix in `pyproject.toml`, `.claude-plugin/plugin.json` and `.claude-plugin/marketplace.json`
   (`python3 scripts/check_version.py` must pass), `uv lock`, and merge to `master`.
2. GitHub, Actions, **Release**, Run workflow on `master`, `version` = `X.Y.Z` (no `v`).
   Or: `gh workflow run release.yml -f version=X.Y.Z`.
3. The workflow runs, in order:
   - `prepare`: refuses unless run on `master`, the version is `X.Y.Z`, the tag does not exist and
     `check_version.py vX.Y.Z` passes; records the dispatch commit (`github.sha`) as the release commit.
   - `ci` (reusable `ci.yml`, checking out exactly that commit): `python` (lint, unit tests), `ui`, `e2e` (Playwright on the fixture
     source) and `integration` (`pytest -m integration`, VictoriaMetrics testcontainers) must all be
     green. The `network` job is disabled for releases (it only runs on push/PR, non-blocking).
   - `stress` (reusable `stress.yml`, small counts: e2e `--repeat-each 2` plain and 4x CPU-throttled,
     unit x2 with different `PYTHONHASHSEED`s, vitest x2 shuffled): any failure, including a test
     that only passed on retry, blocks the release. Before dispatching, check that the latest
     scheduled **Stress** run on `master` (nightly, or run it by hand: `gh workflow run stress.yml
     -f e2e_repeat=5 -f repeat=5`) is green; a red one is a P0 flake bug to fix, never to re-run
     until green.
   - `tag`: only after all of the above and `binaries`, writes the release's pins
     (`scripts/telemetry-nerd.pins`, `scripts/tn-shell.pins`), packs the npm platform packages
     (`scripts/npm_packages.py pack`, checked against the pins) and the plugin's `package.json` +
     `package-lock.json` (`npm_packages.py lock --tarballs`), commits those four files as a child of
     the tested sha (it refuses if anything else differs), and puts the annotated tag `vX.Y.Z` on
     that commit. So the plugin tree at the tag installs exactly the binaries this run built.
   - `npm`: after `tag`, `npm publish --access public` for each
     `@fewbytes/telemetry-nerd-<os>-<cpu>` tarball, skipping a version already on npm. Auth is npm
     trusted publishing only (OIDC: no token, no secret), which also makes the provenance
     statement. A dry run runs `npm publish --dry-run`. A new package needs the one-time setup in
     "A new npm package" below.
   - `image`: builds and pushes the slim and `-full` images (`image.yml`) for that tag, both arches,
     with the `binaries` job's static musl daemons inside (`DAEMON=prebuilt`): no Rust compile
     under QEMU (over an hour for arm64).
   - `wheel` (after `ci`, beside `tag`): `uv build --wheel` on the tested sha: the compute worker
     (`telemetry-nerd-compute`; the UI is in the binaries). It must install under
     `constraints.txt` and answer `telemetry-nerd-compute --version --json`.
   - `binaries` (beside `ci`, after `ui-dist`): per target (`x86_64-unknown-linux-musl`,
     `aarch64-unknown-linux-musl`, `aarch64-apple-darwin`, `x86_64-apple-darwin`) the daemon
     `telemetry-nerd-<target>` (UI embedded) and `tn-shell-<target>`; Linux is static musl via
     `scripts/build-musl` (Alpine), macOS native; every target links DuckDB's official static
     library (`scripts/duckdb-lib`, pinned in `scripts/duckdb.pins`), so no build compiles DuckDB. `scripts/smoke-binaries.sh` checks each (`--version`, static
     linking, `serve` + `/api/health` + an MCP `plot_data` through DuckDB, the embedded UI), then
     they are attested (`gh attestation verify <file> --repo Fewbytes/telemetry-nerd`).
   - `github-release`: after `tag`, `npm`, `wheel` and `binaries`, creates the GitHub release for the
     tag with generated notes and the no-node install line, and attaches the wheel,
     `constraints.txt`, the binaries, `tn-shell.pins` and `telemetry-nerd.pins`.
4. If a gate fails nothing is tagged or published; fix and run the workflow again.
5. If `image`, `wheel`, `binaries` or `github-release` fails after the tag exists, use "Re-run failed jobs" on that Release run. Never
   delete and re-tag. Tagged commit = tested commit, even if master moved on meanwhile.
6. After the tag exists, put the release commit on master and bump to the next `-dev` version
   (`0.1.3-dev`) the same way, linear history:

   ```bash
   git pull --rebase && git cherry-pick vX.Y.Z   # the pins + package.json + package-lock.json
   # then the -dev bump commit
   ```

   `scripts/tn-launch` checks a downloaded `telemetry-nerd` and `tn-shell` against the pins, never
   against the release page (spec 2026-12-24 section 8.4); Claude Code installs the one
   `@fewbytes/telemetry-nerd-<os>-<cpu>` the lock names for the machine. A master snapshot of the
   plugin runs the last release's binary until the next release.
7. If you add a tag ruleset for `v*`, it must allow `github-actions[bot]` to create tags.

## Stress runs and flakes

Policy: a flaky test is a P0 bug and retries never hide one. Playwright runs with
`failOnFlakyTests` (CI keeps one retry only so the failure records both attempts and a trace).
Locally: `just e2e-stress n=5` (repeat-each plus 4x CPU throttle, `E2E_CPU_THROTTLE`) and
`just test-stress n=3` (unit under different hash seeds, vitest shuffled). The release (and a manual)
stress run also runs `-m calibration` once (`just test-calibration`); the nightly one does not.

## Why the image is built inside the workflow

A tag pushed with the default `GITHUB_TOKEN` does not trigger other workflows, so `ci.yml`'s tag
trigger would never fire for it. `release.yml` therefore calls `image.yml` directly. `ci.yml`
keeps a tag-push `image` job (same gates: python, ui, e2e, integration) only as a safety net for a
tag pushed by a person.

## Test groups

| Marker | What | Command | CI |
| --- | --- | --- | --- |
| (none) | unit tests | `just test` | required |
| `integration` | VictoriaMetrics containers (testcontainers; needs a Docker-compatible socket) | `just test-integration` | required, gates release |
| `network` | public-internet sources, Grafana, Wikimedia | `just test-network` | non-blocking, one retry |
| `calibration` | statistical calibration: Monte Carlo false-alarm, coverage and power rates over many seeds | `just test-calibration` | not per commit (not in `just ci`); `ci.yml` runs it when a push or PR touches model/statistics code, `stress.yml` on every release (not nightly) |

## A new npm package (one-time)

npm sets up trusted publishing on a package that exists, so a new
`@fewbytes/telemetry-nerd-<os>-<cpu>` is published once by hand as a placeholder `0.0.0`. Never
publish a real release by hand: its binary would not match the pins of the release commit.

```bash
npm login                                   # your account, 2FA on
for pkg in @fewbytes/telemetry-nerd-{linux-x64,linux-arm64,darwin-x64,darwin-arm64}; do
  d=$(mktemp -d)
  printf '{"name": "%s", "version": "0.0.0", "license": "Apache-2.0",\n "description": "Placeholder: the telemetry-nerd binary for this platform is published from CI.",\n "repository": {"type": "git", "url": "git+https://github.com/Fewbytes/telemetry-nerd.git"}}\n' "$pkg" > "$d/package.json"
  (cd "$d" && npm publish --access public)
done
```

Then, for each package, on npmjs.com: Settings -> Trusted publishing -> GitHub Actions, with
organization `Fewbytes`, repository `telemetry-nerd`, workflow `release.yml`, no environment, and
**npm publish** ticked. A config made after 2026-09-03 allows only `npm stage publish` by
default, which would hold every CI release until a 2FA approval. With npm >= 11.15 the same is
`npm trust github <pkg> --repo Fewbytes/telemetry-nerd --file release.yml --allow-publish`.
Then Settings -> Publishing access: "Require two-factor authentication and disallow tokens", so
only the workflow (and you, with 2FA) can publish.
