"""The Python compute process (spec docs/superpowers/specs/2026-12-24-rust-daemon-python-compute-
design.md): models and the analysis core behind a JSON-RPC worker that the Rust daemon spawns
(`telemetry-nerd-compute serve`). `server` reads requests, `handlers` runs the fourteen methods
over a request's inputs (`view`); `protocol` and `version` are the wire contract (the committed
`compute.schema.json` is built into both sides)."""
