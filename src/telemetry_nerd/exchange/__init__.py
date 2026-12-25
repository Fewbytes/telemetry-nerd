"""Tier-2 data exchange through per-run directories (spec 5.2).

`fmt` (stdlib only) is shared by the kernel-side `telemetry_nerd.tn` and the ingest (`run`,
`plan`, answered by the kernel for the Rust daemon); keep this package `__init__` empty so
importing `fmt` stays light.
"""
