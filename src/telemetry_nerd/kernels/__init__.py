"""Tier-2 code execution inside a kernel subprocess the Rust daemon launches (spec 5.2).

`loop` is the kernel (an exec loop: `telemetry-nerd-compute kernel`), `launch` applies its
limits and parent-death handling first thing (with `cgroups`), and `runtime` is imported inside
the kernel to apply per-run state. Kept import-free so the kernel side stays light.
"""
