import { defineConfig } from "@playwright/test";

// The daemon is the Rust binary (69ix.27.4): TN_DAEMON_BIN, default the release build
// (`just daemon`: cargo build --release -p tn-daemon), serving ui/dist (`npm run build`). Its
// compute worker, also the tier-2 kernel, is `telemetry-nerd-compute` from ../.venv (`uv sync`),
// never a download.
// Ports are overridable so parallel sessions can run e2e on random free ports:
// E2E_PORT (daemon, default 7071) and E2E_FIXTURE_PORT (fixture source, default E2E_PORT + 1).
const port = Number(process.env.E2E_PORT ?? 7071);
const daemon = `http://127.0.0.1:${port}`;
// The daemon's only source is the fixture PromQL server (bead y7hb): seeded in-process with the
// synthetic demo series anchored at its start, no VictoriaMetrics, no podman. Specs add their own
// series through its import endpoint (helpers.FIXTURE).
// The fixture is a Prometheus-flavour engine, so e2e exercises the daemon's Prometheus paths.
// VictoriaMetrics paths (rollup, nocache, the VM missing-data profile, keep_metric_names, tiled
// littles) are covered by recorded-response unit tests and tests/integration.
const fixturePort = Number(process.env.E2E_FIXTURE_PORT ?? port + 1);
const fixture = `http://127.0.0.1:${fixturePort}`;
const bin = process.env.TN_DAEMON_BIN ?? "../rust/target/release/telemetry-nerd";

export default defineConfig({
  testDir: "e2e",
  // serialize: tests share one daemon, and it has one active workspace. Each test runs in a fresh
  // workspace of its own (e2e/fixtures.ts) and writes global state (catalog, lessons, channel
  // cursors) only under its own names, so any order and any --repeat-each pass (zek0.2).
  workers: 1,
  // A pass-on-retry is a FAILURE (zek0 policy: a flake is a P0 bug). CI keeps one retry only so
  // the failing run records both attempts and a trace (trace: on-first-retry); failOnFlakyTests
  // makes the run red regardless of whether the retry passed. Locally: no retry, no trace noise.
  retries: process.env.CI ? 1 : 0,
  failOnFlakyTests: true,
  use: { baseURL: daemon, trace: process.env.CI ? "on-first-retry" : "off" },
  webServer: [
    {
      command: `uv run --directory .. python -m telemetry_nerd.devtools.promfixture --port ${fixturePort}`,
      url: `${fixture}/api/v1/status/buildinfo`,
      reuseExistingServer: false,
      timeout: 60_000,
    },
    {
      command:
        `PATH="$PWD/../.venv/bin:$PATH" ${bin} serve --port ${port} --ui-dir dist ` +
        `--data-dir "$(mktemp -d)" --source-url ${fixture} --source-flavor prometheus`,
      url: `${daemon}/api/panels`,
      reuseExistingServer: false,
      timeout: 60_000,
    },
  ],
});
