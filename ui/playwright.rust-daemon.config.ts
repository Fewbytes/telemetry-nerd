import base from "./playwright.config";

// The e2e specs the Rust daemon passes (69ix.23, 69ix.24; opt-in): the same fixture source, but
// the daemon port is served by `telemetry-nerd serve` of the Rust binary with TN_COMPUTE=off, no
// Python behind it. A spec joins once every test in it passes: the rest still need compute,
// findings/threads/annotations (69ix.39, 69ix.42) or show_binding. Build first:
//   cargo build --release --manifest-path ../rust/Cargo.toml --workspace
//   npx playwright test -c playwright.rust-daemon.config.ts
const port = Number(process.env.E2E_PORT ?? 7071);
const fixturePort = Number(process.env.E2E_FIXTURE_PORT ?? port + 1);
const bin = process.env.TN_DAEMON_BIN ?? "../rust/target/release/telemetry-nerd";
const servers = Array.isArray(base.webServer) ? base.webServer : [];

export default {
  ...base,
  testMatch: [
    "autochart.spec.ts",
    "card.spec.ts",
    "catalog.spec.ts",
    "cautious-type.spec.ts",
    "collapse-panel.spec.ts",
    "context-lines.spec.ts",
    "context.spec.ts",
    "distribution.spec.ts",
    "highlight.spec.ts",
    "how-to-read.spec.ts",
    "missing-data.spec.ts",
    "panel-resize.spec.ts",
    "ratio-bars.spec.ts",
    "series-labels.spec.ts",
    "settings-mode.spec.ts",
    "simple-panel.spec.ts",
    "simple-peek.spec.ts",
    "simple-sidebar.spec.ts",
    "skeleton.spec.ts",
    "sparse-points.spec.ts",
    "supplied-rug.spec.ts",
    "time-selector.spec.ts",
    "workspaces.spec.ts",
    "yref.spec.ts",
    "yview.spec.ts",
  ],
  webServer: [
    servers[0],
    {
      ...servers[1],
      command:
        `TN_COMPUTE=off ${bin} serve --port ${port} --ui-dir dist --data-dir "$(mktemp -d)" ` +
        `--source-url http://127.0.0.1:${fixturePort} --source-flavor prometheus`,
    },
  ],
};
