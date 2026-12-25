"""`telemetry-nerd-compute` (spec 2.1, 2.5, 7.3): `serve` (fd 3 or --listen), `kernel` (the tier-2
exec loop, fd 3), `--version --json`."""

from __future__ import annotations

import argparse
import os
import sys


def main(argv: list[str] | None = None) -> None:
    p = argparse.ArgumentParser(prog="telemetry-nerd-compute")
    p.add_argument("--version", action="store_true", help="print what this install is")
    p.add_argument("--json", action="store_true", help="with --version: as JSON (the probe)")
    sub = p.add_subparsers(dest="cmd")
    s = sub.add_parser("serve", help="serve the compute protocol")
    s.add_argument("--listen", help="unix:PATH: accept connections there (debugging)")
    s.add_argument("--parent-pid", type=int, default=0, help="exit when this process is gone")
    s.add_argument("--memory-mb", type=int, default=0, help="RLIMIT_AS (and a cgroup cap)")
    k = sub.add_parser("kernel", help="run tier-2 code: the exec loop on fd 3")
    k.add_argument("--parent-pid", type=int, default=0, help="exit when this process is gone")
    k.add_argument("--memory-mb", type=int, default=0, help="RLIMIT_AS (and a cgroup cap)")
    args = p.parse_args(sys.argv[1:] if argv is None else argv)
    if args.version:
        from telemetry_nerd.compute import protocol, version

        h = version.info(heavy=False)
        if args.json:
            sys.stdout.buffer.write(protocol.encode(h))
        else:
            print(f"{h.package} {h.version} (protocol {h.protocol}, python {h.python})")
        return
    if args.cmd not in ("serve", "kernel"):
        p.error("nothing to do: serve, kernel, or --version")
    # limits first, before numpy and polars are imported (stdlib only up to here)
    from telemetry_nerd.kernels import launch

    launch.start(args.parent_pid, args.memory_mb, watchdog=args.cmd == "kernel")
    import faulthandler

    faulthandler.enable()  # a native crash leaves a Python traceback in the log
    if args.cmd == "kernel":
        from telemetry_nerd.kernels import loop

        loop.serve_fd(int(os.environ.get("TN_COMPUTE_FD", "3")))
        return
    from telemetry_nerd.compute import server

    if args.listen:
        server.serve_listen(args.listen)
    else:
        server.serve_fd(int(os.environ.get("TN_COMPUTE_FD", "3")))


if __name__ == "__main__":
    main()
