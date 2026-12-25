import base from "./playwright.config";

// The e2e specs the Rust daemon passes (69ix.23, 69ix.24, 69ix.39, 69ix.42, 69ix.44; opt-in): the
// same fixture source, but the daemon port is served by `telemetry-nerd serve` of the Rust binary with
// TN_COMPUTE=off, no Python behind it. A spec joins once every test in it passes: the rest still
// need compute, tables (69ix.42, 69ix.46) or code (69ix.26). Build first:
//   cargo build --release --manifest-path ../rust/Cargo.toml --workspace
//   npx playwright test -c playwright.rust-daemon.config.ts
// TN_DAEMON_COMPUTE=on (or a compute command line) runs the daemon with compute (69ix.25): the
// compute specs join, and `telemetry-nerd-compute` comes from ../.venv (`uv sync`), never a
// download; it is also the tier-2 kernel (code-view, 69ix.26). Unset or `off` keeps the
// agent-only run above.
const compute = process.env.TN_DAEMON_COMPUTE ?? "off";
const computeSpecs = [
  "code-view.spec.ts",
  "export.spec.ts",
  "fleet.spec.ts",
  "littles-raw.spec.ts",
  "marginal.spec.ts",
  "overlays.spec.ts",
  "seasonal.spec.ts",
  "signal.spec.ts",
  "simple-marginal-fetch.spec.ts",
  "spc.spec.ts",
];
const computeEnv =
  compute === "off"
    ? "TN_COMPUTE=off"
    : `PATH="$PWD/../.venv/bin:$PATH" TN_COMPUTE=${compute === "on" ? "on" : JSON.stringify(compute)}`;
const port = Number(process.env.E2E_PORT ?? 7071);
const fixturePort = Number(process.env.E2E_FIXTURE_PORT ?? port + 1);
const bin = process.env.TN_DAEMON_BIN ?? "../rust/target/release/telemetry-nerd";
const servers = Array.isArray(base.webServer) ? base.webServer : [];

export default {
  ...base,
  testMatch: [
    "autochart.spec.ts",
    "binding-group.spec.ts",
    "card.spec.ts",
    "catalog.spec.ts",
    "cautious-type.spec.ts",
    "chat.spec.ts",
    "collapse-panel.spec.ts",
    "connection.spec.ts",
    "context-lines.spec.ts",
    "context.spec.ts",
    "distribution.spec.ts",
    "export-pdf.spec.ts",
    "findings.spec.ts",
    "highlight.spec.ts",
    "how-to-read.spec.ts",
    "hypothesis-hide.spec.ts",
    "missing-data.spec.ts",
    "panel-resize.spec.ts",
    "proposals.spec.ts",
    "ratio-bars.spec.ts",
    "series-labels.spec.ts",
    "settings-mode.spec.ts",
    "simple-band-legend.spec.ts",
    "simple-notes.spec.ts",
    "simple-panel.spec.ts",
    "simple-peek.spec.ts",
    "simple-sidebar.spec.ts",
    "skeleton.spec.ts",
    "sparse-points.spec.ts",
    "supplied-rug.spec.ts",
    "theme.spec.ts",
    "time-selector.spec.ts",
    "workspace.spec.ts",
    "workspaces.spec.ts",
    "yref.spec.ts",
    "yview.spec.ts",
    ...(compute === "off" ? [] : computeSpecs),
  ],
  webServer: [
    servers[0],
    {
      ...servers[1],
      command:
        `${computeEnv} ${bin} serve --port ${port} --ui-dir dist --data-dir "$(mktemp -d)" ` +
        `--source-url http://127.0.0.1:${fixturePort} --source-flavor prometheus`,
    },
  ],
};
