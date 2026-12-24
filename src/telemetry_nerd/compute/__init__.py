"""The Python compute process (spec docs/superpowers/specs/2026-12-24-rust-daemon-python-compute-
design.md, P1): models and the analysis core behind a JSON-RPC worker, so the daemon never runs a
model in its own process. Worker side: `server`, `handlers`, `view`. Daemon side: `pool`,
`inputs`, `client`. Shared: `protocol`, `version`."""
