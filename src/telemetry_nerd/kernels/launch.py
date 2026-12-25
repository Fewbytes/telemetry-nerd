"""Limits and parent-death handling of a kernel or compute worker, applied first thing in the
process (`telemetry-nerd-compute kernel|serve --parent-pid PID --memory-mb N`), before numpy and
polars are imported. Stdlib only (as its `kernels.cgroups` sibling).

Parent death (the daemon is SIGKILLed or crashes, so it cannot shut kernels down):
- Linux: PR_SET_PDEATHSIG=SIGKILL makes the OS kill the kernel the moment the daemon dies.
- All POSIX: a forked watchdog process polls the daemon pid and SIGKILLs the kernel's process
  group (kernel + anything user code spawned) when it is gone. It is a separate process, so a
  kernel stuck in C code holding the GIL is still killed.
- The kernel exits when its socket to the daemon reaches EOF (`kernels.loop`).
"""

from __future__ import annotations

import os
import signal
import sys
import time

WATCHDOG_POLL_S = 0.5


def set_memory_limit(memory_mb: int) -> bool:
    """Cap this kernel process's memory (Linux only; macOS enforces neither mechanism).

    Prefers a cgroup v2 `memory.max`, layered with RLIMIT_AS at the same budget rather than
    instead of it: RLIMIT_AS is what gives a single oversized allocation a clean, catchable
    `MemoryError` (checked at `mmap()` time, before any page is touched), while the cgroup is a
    harder-to-evade backstop that covers this process's whole subtree and real charged memory
    (see `kernels.cgroups` for why each is needed). Falls back to RLIMIT_AS alone when cgroup
    v2's memory controller isn't usable here (no permission, no delegation, not mounted).
    Returns whether any limit was applied.
    """
    if memory_mb <= 0:
        return False
    if not sys.platform.startswith("linux"):
        return False

    from telemetry_nerd.kernels import cgroups

    base = cgroups.kernel_base_from_inside()
    if base is not None:
        cgroup_dir = cgroups.create(base, str(os.getpid()), memory_mb)
        if cgroup_dir is not None:
            cgroups.join_self(cgroup_dir)

    import resource

    limit = memory_mb * 1024 * 1024
    _soft, hard = resource.getrlimit(resource.RLIMIT_AS)
    if hard != resource.RLIM_INFINITY:
        limit = min(limit, hard)
    resource.setrlimit(resource.RLIMIT_AS, (limit, hard))
    return True


def _set_pdeathsig() -> None:
    if not sys.platform.startswith("linux"):
        return
    import ctypes

    pr_set_pdeathsig = 1
    try:
        libc = ctypes.CDLL(None, use_errno=True)
        libc.prctl(pr_set_pdeathsig, int(signal.SIGKILL), 0, 0, 0)
    except (OSError, AttributeError):
        pass


def _alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:  # alive, owned by someone else
        pass
    return True


def _watchdog(parent_pid: int) -> None:
    """Child of the kernel, in its process group: when the daemon is gone, SIGKILL the group.

    It never exits on its own while the daemon lives: the daemon stops a kernel by killing its
    whole group, which takes the watchdog with it. (Exiting when the kernel dies would leave
    the kernel's own subprocesses behind on Linux, where PDEATHSIG kills only the kernel.)
    """
    signal.signal(signal.SIGINT, signal.SIG_IGN)  # interrupts go to the whole process group
    try:
        os.closerange(3, 1024)
    except OSError:
        pass
    while _alive(parent_pid):
        time.sleep(WATCHDOG_POLL_S)
    try:
        os.killpg(os.getpgrp(), signal.SIGKILL)
    finally:
        os._exit(0)


def start(parent_pid: int, memory_mb: int, *, watchdog: bool) -> None:
    """Parent-death handling and the memory limit, in this process (a kernel or compute worker).
    `watchdog`: also fork the watchdog (a kernel: it may spawn subprocesses of its own)."""
    if parent_pid:
        _set_pdeathsig()
        if os.getppid() != parent_pid:
            os._exit(1)  # the daemon died before we got here
        if watchdog and hasattr(os, "fork") and os.fork() == 0:  # no threads exist yet
            _watchdog(parent_pid)
    set_memory_limit(memory_mb)
