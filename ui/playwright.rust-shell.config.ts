import base from "./playwright.config";

// The e2e suite against the Rust shell (69ix.9, opt-in): the same specs and fixture source, but
// the daemon port is served by `tn-shell serve`, which runs the daemon binary's `serve` as its
// child on a private port. Build the shell and the binary first:
//   cargo build --release --manifest-path ../rust/Cargo.toml -p tn-shell -p tn-daemon
//   npx playwright test -c playwright.rust-shell.config.ts
const port = Number(process.env.E2E_PORT ?? 7071);
const fixturePort = Number(process.env.E2E_FIXTURE_PORT ?? port + 1);
const shell = process.env.TN_SHELL_BIN ?? "../rust/target/release/tn-shell";
const bin = process.env.TN_DAEMON_BIN ?? "../rust/target/release/telemetry-nerd";
const servers = Array.isArray(base.webServer) ? base.webServer : [];

export default {
  ...base,
  webServer: [
    servers[0],
    {
      ...servers[1],
      command:
        `PATH="$PWD/../.venv/bin:$PATH" ${shell} serve --port ${port} --ui-dir dist --daemon ${bin} -- ` +
        `--data-dir "$(mktemp -d)" --source-url http://127.0.0.1:${fixturePort} --source-flavor prometheus`,
    },
  ],
};
