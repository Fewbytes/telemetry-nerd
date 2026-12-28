set shell := ["bash", "-cu"]

# pytest-xdist workers for `just ci`: the line's check container is capped at 2 CPUs today, so more
# workers than that only add contention. Raise it together with that cap.
pytest_workers := env("PYTEST_WORKERS", "2")

# The daemon binary the black-box, golden, integration and e2e tests drive (tests/blackbox/harness.py
# defaults to it; TN_TEST_DAEMON overrides). `just daemon` builds it.
# CARGO_TARGET_DIR (the line image sets one: its warmed dependencies) moves cargo's output.
target_dir := env("CARGO_TARGET_DIR", justfile_directory() / "rust/target")
daemon_bin := target_dir / "release/telemetry-nerd"
# `just ci` tests a dev-profile daemon: it reuses what rust-check just compiled (seconds, where
# the release profile's thin LTO takes minutes on the line's 2 CPUs), and DuckDB is the
# optimized prebuilt library either way. GitHub's rust jobs and the release build the release one.
ci_bin := target_dir / "debug/telemetry-nerd"

default: test

test:
    uv run pytest

# The assembly line's required check (sweatshop constitution `checks.required`): the witness and
# every maker run it in the Dockerfile.line image. It mirrors the GitHub python, ui and e2e jobs
# and is non-interactive and deterministic. Integration (`-m integration`: testcontainers needs a
# container socket) and network (`-m network`: public internet) stay GitHub-only on purpose, see
# docs/line.md. The Python tests and e2e drive the daemon binary, built here after rust-check.
ci:
    uv sync --locked
    just lint
    python3 scripts/check_version.py
    just rust-check
    cd ui && npm ci
    just ui-build
    cargo build --locked -p tn-daemon --manifest-path rust/Cargo.toml
    TN_TEST_DAEMON={{ci_bin}} uv run pytest -n {{pytest_workers}} --durations=30
    cd ui && npm test
    just ui-check
    TN_TEST_DAEMON={{ci_bin}} TN_DAEMON_BIN={{ci_bin}} just e2e-run

# DuckDB's official static libraries for this host (scripts/duckdb-lib, pinned in
# scripts/duckdb.pins), linked instead of compiling DuckDB: rust/.duckdb/lib points at the shared
# copy in ~/.cache (the line image bakes it, TN_DUCKDB_CACHE). Every cargo recipe runs this first.
duckdb-lib:
    scripts/duckdb-lib --link >/dev/null

# The daemon binary (release; embeds ui/dist when it is built: `just ui-build` first for the UI).
daemon: duckdb-lib
    cargo build --release --locked -p tn-daemon --manifest-path rust/Cargo.toml

# The compute worker's wheel (the `telemetry-nerd-compute` package) into dist/.
compute-wheel:
    uv build --wheel --out-dir dist

# Golden corpus (tests/golden, scripts/golden.py): replay every session against the daemon binary
# (TN_TEST_DAEMON or the release build) and diff with the corpus. Extra args go to golden.py
# (e.g. `just golden-check --session ui_layer`).
# Quint specs: the correct model holds and every bug_* variant fails (scripts/spec; node or a container)
spec *args:
    scripts/spec {{args}}

# Regenerate the conformance traces (tests/conformance/traces) from the spec: random runs of the
# correct model, picked for coverage (scripts/conformance_traces.py; quint via node or a
# container, about a minute). `uv run pytest tests/conformance` replays them against the daemon.
conformance-traces *args:
    uv run python scripts/conformance_traces.py {{args}}

golden-check *args: daemon
    TN_TEST_DAEMON="${TN_TEST_DAEMON:-{{daemon_bin}}}" uv run python scripts/golden.py check {{args}}

# Re-record the corpus from the daemon binary (default into tests/golden/corpus: review the diff;
# `just golden-record --out DIR` records elsewhere).
golden-record *args: daemon
    TN_TEST_DAEMON="${TN_TEST_DAEMON:-{{daemon_bin}}}" uv run python scripts/golden.py record {{args}}

# The Rust code under rust/ (69ix.11, 69ix.40): the cargo workspace (rust/Cargo.toml: the daemon
# crates, linking the prebuilt DuckDB) once, then the standalone tn-nullsim crate. rustfmt,
# clippy with warnings as errors (all features: tn-nullsim's PyO3 module too) and the tests, on
# the committed Cargo.lock.
rust-check: duckdb-lib
    cargo fmt --check --all --manifest-path rust/Cargo.toml
    cargo clippy --locked --workspace --all-targets --all-features --manifest-path rust/Cargo.toml -- -D warnings
    cargo test --locked --workspace --manifest-path rust/Cargo.toml
    cargo fmt --check --manifest-path rust/tn-nullsim/Cargo.toml
    cargo clippy --locked --all-targets --all-features --manifest-path rust/tn-nullsim/Cargo.toml -- -D warnings
    cargo test --locked --manifest-path rust/tn-nullsim/Cargo.toml

# Build the line image (see Dockerfile.line): the toolchain and warmed dependency caches `just ci`
# runs in. `base` is the sweatshop-station image of the line it will run on.
line-image base="localhost/sweatshop-station:dev" tag="telemetry-nerd-line:dev":
    podman build -f Dockerfile.line --build-arg BASE={{base}} -t {{tag}} .

# Container tests (testcontainers: needs a Docker-compatible socket). Required in CI.
# Rootless Podman/applehv (macOS): Ryuk's cleanup sidecar fails to start (socket-mount volume
# rejected), so set TESTCONTAINERS_RYUK_DISABLED=true. Also point DOCKER_HOST at the podman
# machine's API socket, e.g.:
#   export DOCKER_HOST="unix://$(podman machine inspect --format '{{.ConnectionInfo.PodmanSocket.Path}}')"
#   export TESTCONTAINERS_RYUK_DISABLED=true
test-integration: daemon
    TN_TEST_DAEMON="${TN_TEST_DAEMON:-{{daemon_bin}}}" uv run pytest -m integration

# Public-internet tests (public sources, Grafana, Wikimedia). Flaky by nature; non-blocking in CI.
test-network: daemon
    TN_TEST_DAEMON="${TN_TEST_DAEMON:-{{daemon_bin}}}" uv run pytest -m network

# Statistical calibration (`-m calibration`): Monte Carlo rates over many seeds (false alarms,
# interval coverage, power). Deselected by default, so not in `just ci`; GitHub runs it when
# model/statistics code changes (ci.yml `calibration`), nightly and on release (stress.yml).
# Extra args go to pytest (e.g. `just test-calibration tests/unit/test_spc.py`).
test-calibration *args:
    uv run pytest -m calibration -n auto {{args}}

lint:
    uv run ruff check . && uv run ruff format --check .

fmt:
    uv run ruff format . && uv run ruff check --fix .

site-serve:
    cd site && hugo server --buildDrafts

site-build:
    cd site && hugo --minify

site-deploy: site-build
    cd site && npx wrangler deploy

dev-up:
    podman compose -f deploy/dev/compose.yml up -d

dev-down:
    podman compose -f deploy/dev/compose.yml down

seed hours="6":
    uv run python scripts/seed_synthetic.py --url http://127.0.0.1:8428 --hours {{hours}}

# Run a queue-sim scenario (deploy/queue-sim/scenarios/<name>.yaml) as an exporter on :9201;
# ground truth goes to build/queue-sim/<name>.json. Extra args: --port N --speed X --truth F.
queue-sim scenario *args:
    uv run scripts/queue_sim.py {{scenario}} {{args}}

# The daemon binary (`just daemon` first), with the compute worker from this checkout's venv.
serve *args:
    uv run {{daemon_bin}} serve {{args}}

ui-install:
    cd ui && npm install

ui-build:
    cd ui && npm run build

ui-test:
    cd ui && npm test

ui-check:
    cd ui && npx svelte-check --tsconfig ./tsconfig.app.json --fail-on-warnings

ui-dev:
    cd ui && npm run dev

# Build the UI and the daemon binary (it embeds the UI), and run Playwright against a throwaway
# daemon whose only source is the fixture PromQL server (src/telemetry_nerd/devtools/promfixture,
# started by playwright.config.ts): deterministic synthetic data, no VictoriaMetrics, no podman.
# Extra args go to playwright (e.g. `just e2e e2e/fleet.spec.ts`); E2E_PORT / E2E_FIXTURE_PORT
# move the two servers, TN_DAEMON_BIN another binary.
e2e *args:
    just ui-build
    just daemon
    just e2e-run {{args}}

# Playwright on what is built (ui/dist and the binary), no build step.
e2e-run *args:
    cd ui && npx playwright install chromium && TN_DAEMON_BIN="${TN_DAEMON_BIN:-{{daemon_bin}}}" npx playwright test {{args}}

# Flake hunt (bead zek0.1): every test x n, with 4x CPU throttling. A pass-on-retry also fails
# (failOnFlakyTests), so any red here is a real flake or a real bug, never noise.
e2e-stress n="5":
    just ui-build
    just daemon
    cd ui && npx playwright install chromium && TN_DAEMON_BIN="${TN_DAEMON_BIN:-{{daemon_bin}}}" E2E_CPU_THROTTLE=4 npx playwright test --repeat-each {{n}}

# Unit suite x n under different PYTHONHASHSEEDs and pytest-randomly seeds, then vitest x n with
# different shuffle seeds (random order is on by default; this pins and varies the seeds).
test-stress n="3":
    uv run python scripts/stress_unit.py {{n}}
    cd ui && for i in $(seq {{n}}); do npx vitest run --sequence.seed=$i || exit 1; done

# Serve the e2e fixture PromQL source by hand (port 7079; --port N), e.g. to point `just serve
# --source-url http://127.0.0.1:7079 --source-flavor prometheus` at it (dev only: devtools are
# not in the compute wheel).
fixture-source *args:
    uv run python -m telemetry_nerd.devtools.promfixture {{args}}

# Render brand PNGs, favicon.ico and the social card from assets/brand/*.svg into assets/brand/dist.
brand:
    uv run --script scripts/build_brand.py

# Build the UI, the binary (embedding it) and the compute wheel; install the wheel into throwaway
# tool dirs and smoke-test the binary with it (scripts/verify_install.py).
verify-install:
    just ui-build
    just daemon
    uv run scripts/verify_install.py --binary {{daemon_bin}}

image := "telemetry-nerd:dev"

# Build the daemon image (podman by default; `CONTAINER=docker just docker-build` works too).
# podman needs --format docker for the HEALTHCHECK to be kept in the image config.
docker-build:
    c="${CONTAINER:-podman}"; fmt=""; [ "$c" = podman ] && fmt="--format docker"; \
        $c build $fmt -t {{image}} .

# Build the -full variant (adds the `analysis` extra: scipy, statsmodels, scikit-learn, ...).
docker-build-full:
    c="${CONTAINER:-podman}"; fmt=""; [ "$c" = podman ] && fmt="--format docker"; \
        $c build $fmt --build-arg EXTRAS=analysis -t {{image}}-full .

# Run the daemon image: UI at http://127.0.0.1:7070, data in the named volume tn-data.
# Set TN_SOURCE_URL to a source reachable from the container (host: host.containers.internal).
docker-run *args:
    ${CONTAINER:-podman} run --rm -p 127.0.0.1:7070:7070 -v tn-data:/data \
        -e TN_SOURCE_URL="${TN_SOURCE_URL:-http://host.containers.internal:8428}" {{args}} {{image}}

lab-up:
    podman compose -f deploy/missing-data-lab/compose.yml up -d

lab-down:
    podman compose -f deploy/missing-data-lab/compose.yml down -v

# --- OpenTelemetry demo (deploy/demo; docs/demo.md): own compose project tn-demo, VM on :8429 ---
demo_compose := "podman compose -f deploy/demo/compose.yml"

# Bring the trimmed demo up; `just demo-up full` adds frontend-proxy/flagd-ui/image-provider.
demo-up profile="":
    {{demo_compose}} {{ if profile != "" { "--profile " + profile } else { "" } }} up -d

# Stop the demo; the VictoriaMetrics volume (tn-demo_tn-demo-vmdata) is kept.
demo-down:
    {{demo_compose}} --profile full --profile spike --profile queue-sim down

# Stop the demo AND wipe its metrics volume. Never touches deploy/dev.
demo-reset:
    {{demo_compose}} --profile full --profile spike --profile queue-sim down -v

demo-ps:
    {{demo_compose}} --profile full --profile spike --profile queue-sim ps

# List / get / set flagd flags: `just demo-flag set paymentFailure 50%`, `just demo-flag off`.
demo-flag *args:
    uv run scripts/demo_flag.py {{args}}

# --- Scenarios (docs/demo.md, bead 1h9.5): flagd fault schedules + ground-truth JSON ---

# List scenario definitions (scenarios/*.yml).
scenario-list:
    uv run scripts/scenario.py list

# Run one against the running demo in real time (~13 min); writes scenarios/runs/<name>-<ts>.json.
# Extra args: --scale 0.3 (shorter), --dry-run, --force.
scenario name *args:
    uv run scripts/scenario.py run {{name}} {{args}}

# --- Scenario evals (bead d77.3, spec §10): score an investigation against ground truth ---

# Offline by default (canned snapshot fixture or --snapshot/--truth). --live runs the scenario
# and an isolated daemon; --live --claude adds headless Claude Code (SPENDS TOKENS; never in CI).
eval scenario *args:
    uv run scripts/eval_scenario.py {{scenario}} {{args}}
