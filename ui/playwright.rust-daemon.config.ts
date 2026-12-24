import base from "./playwright.config";

// The e2e specs the Rust daemon has ported (69ix.23, opt-in): the same fixture source, but the
// daemon port is served by `telemetry-nerd serve` of the Rust binary, no Python behind it.
// Only the inline-data specs run: every other route answers 501 until it is ported. Build first:
//   cargo build --release --manifest-path ../rust/tn-daemon/Cargo.toml
//   npx playwright test -c playwright.rust-daemon.config.ts
const port = Number(process.env.E2E_PORT ?? 7071);
const fixturePort = Number(process.env.E2E_FIXTURE_PORT ?? port + 1);
const bin = process.env.TN_DAEMON_BIN ?? "../rust/target/release/telemetry-nerd";
const servers = Array.isArray(base.webServer) ? base.webServer : [];

export default {
  ...base,
  testMatch: ["cautious-type.spec.ts", "ratio-bars.spec.ts", "supplied-rug.spec.ts"],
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
