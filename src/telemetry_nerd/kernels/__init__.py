"""Tier-2 code execution: one kernel subprocess per workspace (spec §5.2).

`manager` is the daemon side (`KernelManager.execute`), `loop` is the kernel (an exec loop:
`telemetry-nerd-compute kernel`), `launch` applies its limits and parent-death handling first
thing, and `runtime` is imported inside the kernel to apply per-run state. Kept import-free so
the kernel side stays light.
"""
