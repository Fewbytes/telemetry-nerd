# Upgrading to 0.3

0.3 replaces the Python daemon with one native binary, `telemetry-nerd` (Rust). Python becomes
optional: it is needed only for the models and for `run_code` (the compute worker,
`telemetry-nerd-compute`). There is no compatibility layer; one upgrade moves everything.

## What changes for you

- **Install.** The Claude Code plugin brings the binary itself: an npm package per platform
  (`@fewbytes/telemetry-nerd-<os>-<cpu>`, Linux x86_64/arm64 static, macOS Intel/Apple silicon),
  with a pinned, checksummed download at session start as the fallback. `uv tool install
  telemetry-nerd` no longer installs a daemon; remove the old one with `uv tool uninstall
  telemetry-nerd`. Installing by hand: download the binary for your platform from the GitHub
  release (`docs/install.md`).
- **Compute is optional.** Without `telemetry-nerd-compute`, every tool except the models
  (analyze, spectrum, fleet, compare_seasonal, check_littles_law, binding_verdict,
  operating_profile) and `run_code` works; those answer `compute_unavailable` with the install
  command. Nothing downloads Python for you. The compute package needs Python >= 3.12 and must be
  the same version as the binary (`docs/install.md`, Compute).
- **Workspaces start fresh; the catalog carries over.** Same data dir
  (`~/.local/share/telemetry-nerd`, or `TN_DATA_DIR`) and port (7070). 0.3 keeps each workspace
  in its own file (`workspaces/<id>/workspace.db`) and does not import 0.2's `workspace.db`:
  0.2's workspaces, panels, findings, lessons and recorded sources are not shown. The old file
  is left where it is (delete it when you no longer need it). The metric catalog (`catalog.db`)
  carries over, and `series.duckdb` is kept when it can be read; otherwise it is renamed
  `series.duckdb.pre-0.3`.
- **Each Claude session has its own workspace.** Switching workspace in one session, or looking
  at another workspace in the UI, no longer moves other sessions. Close a workspace (it becomes
  read-only) from the UI's workspace menu or `workspace_close`; reopen it with
  `workspace_reopen`. Delete takes a closed workspace.
- **Claude Code channels are gone.** Drop `--dangerously-load-development-channels
  server:telemetry-nerd` from your `claude` command line: messages from the workspace UI reach
  Claude through the plugin's prompt hook.
- **The container image** runs the binary (`telemetry-nerd serve`) with the compute worker
  included, the same `/data` volume and port; the `-full` variant adds the `analysis` extra
  (scipy, statsmodels, scikit-learn, ...). Its healthcheck is `telemetry-nerd health`.
- **Faster and smaller at rest.** The daemon is ready in ~60 ms (was ~1.7 s) and idles at ~90 MB
  (was ~270 MB). DuckDB's parquet, ICU and JSON extensions are built in: nothing is fetched at
  run time.
- **Public sources.** `cern-eos` and `cern-openstack` are removed (CERN retired both
  datasources); `cern-dbod` remains.

## For scripts and development setups

- The Python package is `telemetry-nerd-compute` (command `telemetry-nerd-compute`); it has no
  `serve`, `bridge`, `ensure` or `pending` commands. The hooks are `telemetry-nerd hook ensure`
  and `telemetry-nerd hook pending`.
- `TN_SHELL_PYTHON` is replaced by `TN_DAEMON_CMD` (the command tn-shell starts as the daemon).
- `TN_COMPUTE` takes the compute command line (or `off`).
