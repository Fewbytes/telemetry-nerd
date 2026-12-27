"""The npm platform packages that carry the telemetry-nerd binaries to the plugin (69ix.27.1).

Claude Code installs a plugin's npm dependencies when it copies the plugin into its cache: it
needs `package.json` and a `package-lock.json` (lockfileVersion 2 or 3) at the plugin root, every
dependency a registry package pinned to an exact version, and it runs npm with lifecycle scripts
off (docs: code.claude.com/docs/en/plugins/loading#node-js-package-dependencies). So, esbuild
style: one package per os/cpu, no install scripts, the root lists all four as
`optionalDependencies`, and npm skips the three whose `os`/`cpu` do not match.

    @fewbytes/telemetry-nerd-linux-x64      <- x86_64-unknown-linux-musl   (static: every Linux libc)
    @fewbytes/telemetry-nerd-linux-arm64    <- aarch64-unknown-linux-musl
    @fewbytes/telemetry-nerd-darwin-x64     <- x86_64-apple-darwin
    @fewbytes/telemetry-nerd-darwin-arm64   <- aarch64-apple-darwin

Each package holds `bin/telemetry-nerd` and `bin/tn-shell`, the release assets byte for byte
(checked against the release's pins files), so the binary in node_modules has the pinned sha256.
`scripts/tn-launch` runs `node_modules/@fewbytes/telemetry-nerd-<os>-<cpu>/bin/telemetry-nerd` and falls
back to the pinned download when npm did not run (no npm on PATH, an in-place plugin, a failed or
timed-out install).

    # the release: package tarballs from the assets (`npm publish <tgz>` each)
    python3 scripts/npm_packages.py pack --assets DIR --version X.Y.Z --out DIR
    # the plugin tree: package.json + package-lock.json at the plugin root, integrity from the
    # tarballs `pack` wrote (or, with --registry, from the published packages' metadata)
    python3 scripts/npm_packages.py lock --version X.Y.Z --tarballs DIR --plugin-root .

Standard library only: release tooling, not part of the plugin's runtime.
"""

from __future__ import annotations

import argparse
import base64
import gzip
import hashlib
import io
import json
import sys
import tarfile
import urllib.request
from dataclasses import dataclass
from pathlib import Path

REGISTRY = "https://registry.npmjs.org"
REPO = "https://github.com/Fewbytes/telemetry-nerd"
ROOT_NAME = "telemetry-nerd-plugin"
BINARIES = ("telemetry-nerd", "tn-shell")


SCOPE = "@fewbytes"


@dataclass(frozen=True)
class Platform:
    os: str
    cpu: str
    target: str
    label: str

    @property
    def basename(self) -> str:
        return f"telemetry-nerd-{self.os}-{self.cpu}"

    @property
    def name(self) -> str:
        return f"{SCOPE}/{self.basename}"


PLATFORMS = (
    Platform("linux", "x64", "x86_64-unknown-linux-musl", "Linux x86_64 (static musl)"),
    Platform("linux", "arm64", "aarch64-unknown-linux-musl", "Linux arm64 (static musl)"),
    Platform("darwin", "x64", "x86_64-apple-darwin", "macOS Intel"),
    Platform("darwin", "arm64", "aarch64-apple-darwin", "macOS Apple silicon"),
)


def read_pins(path: Path) -> dict[str, tuple[str, str]]:
    """`<version> <target> <sha256>` lines: target -> (version, sha256)."""
    pins: dict[str, tuple[str, str]] = {}
    for line in path.read_text().splitlines():
        parts = line.split()
        if not parts or parts[0].startswith("#"):
            continue
        if len(parts) != 3:
            raise SystemExit(f"{path}: bad pin line {line!r}")
        version, target, sha = parts
        pins[target] = (version, sha)
    return pins


def package_json(p: Platform, version: str) -> dict:
    # no "scripts" and no "bin": nothing runs at install, nothing is linked onto PATH
    return {
        "name": p.name,
        "version": version,
        "description": f"The telemetry-nerd binaries for {p.label} ({p.target}), "
        "for the Telemetry Nerd Claude Code plugin",
        "license": "Apache-2.0",
        "homepage": REPO,
        "repository": {"type": "git", "url": f"git+{REPO}.git"},
        "os": [p.os],
        "cpu": [p.cpu],
        "files": ["bin/"],
        "preferUnplugged": True,
        # scoped packages publish private by default
        "publishConfig": {"access": "public", "provenance": True},
    }


def _readme(p: Platform, version: str) -> str:
    return (
        f"# {p.name}\n\n"
        f"`bin/telemetry-nerd` and `bin/tn-shell` of Telemetry Nerd v{version} for {p.label}, "
        f"the release assets `telemetry-nerd-{p.target}` and `tn-shell-{p.target}` byte for "
        f"byte (`gh attestation verify bin/telemetry-nerd --repo Fewbytes/telemetry-nerd`).\n\n"
        f"Installed by the plugin's package.json as an optional dependency; see {REPO}.\n"
    )


def _tar_member(tar: tarfile.TarFile, name: str, data: bytes, mode: int) -> None:
    info = tarfile.TarInfo(f"package/{name}")
    info.size = len(data)
    info.mode = mode
    info.mtime = 0
    info.uid = info.gid = 0
    info.uname = info.gname = ""
    tar.addfile(info, io.BytesIO(data))


def build_tarball(
    p: Platform, version: str, binaries: dict[str, bytes], license_text: str
) -> bytes:
    """The npm package tarball (`package/...`), deterministic: fixed order, mtime 0, owner 0."""
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.USTAR_FORMAT) as tar:
        files = [
            ("package.json", (json.dumps(package_json(p, version), indent=2) + "\n").encode()),
            ("README.md", _readme(p, version).encode()),
            ("LICENSE", license_text.encode()),
        ]
        for name, data in files:
            _tar_member(tar, name, data, 0o644)
        for b in BINARIES:
            _tar_member(tar, f"bin/{b}", binaries[b], 0o755)
    out = io.BytesIO()
    with gzip.GzipFile(fileobj=out, mode="wb", mtime=0, compresslevel=9) as gz:
        gz.write(raw.getvalue())
    return out.getvalue()


def integrity(data: bytes) -> str:
    return "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode()


def tarball_name(p: Platform, version: str) -> str:
    # npm names a scoped package's tarball after the unscoped part (the registry's /-/ path too)
    return f"{p.basename}-{version}.tgz"


def pack(assets: Path, version: str, out: Path, pins_dir: Path | None, license_file: Path) -> None:
    pins_dir = pins_dir or assets
    pins = {b: read_pins(pins_dir / f"{b}.pins") for b in BINARIES}
    out.mkdir(parents=True, exist_ok=True)
    license_text = license_file.read_text()
    for p in PLATFORMS:
        binaries: dict[str, bytes] = {}
        for b in BINARIES:
            pin = pins[b].get(p.target)
            if pin is None:
                raise SystemExit(f"{b}.pins has no line for {p.target}")
            pin_version, sha = pin
            if pin_version != version:
                raise SystemExit(f"{b}.pins pins {p.target} at {pin_version}, not {version}")
            data = (assets / f"{b}-{p.target}").read_bytes()
            got = hashlib.sha256(data).hexdigest()
            if got != sha:
                raise SystemExit(f"{b}-{p.target}: sha256 {got}, pinned {sha}")
            binaries[b] = data
        tgz = build_tarball(p, version, binaries, license_text)
        (out / tarball_name(p, version)).write_bytes(tgz)
        print(f"{tarball_name(p, version)} {integrity(tgz)}")


def _registry_integrity(registry: str, p: Platform, version: str) -> str:
    with urllib.request.urlopen(
        f"{registry}/{p.name.replace('/', '%2f')}/{version}", timeout=30
    ) as r:
        return json.load(r)["dist"]["integrity"]


def lock_files(version: str, integrities: dict[str, str], registry: str = REGISTRY) -> tuple:
    """(package.json, package-lock.json) for the plugin root, as dicts."""
    deps = {p.name: version for p in sorted(PLATFORMS, key=lambda p: p.name)}
    root = {
        "name": ROOT_NAME,
        "private": True,
        "description": "The Telemetry Nerd plugin's binaries: Claude Code installs the one "
        "for this platform (scripts/tn-launch; generated by scripts/npm_packages.py)",
        "license": "Apache-2.0",
        "optionalDependencies": deps,
    }
    packages: dict[str, dict] = {
        "": {"name": ROOT_NAME, "license": "Apache-2.0", "optionalDependencies": deps}
    }
    for p in sorted(PLATFORMS, key=lambda p: p.name):
        packages[f"node_modules/{p.name}"] = {
            "version": version,
            "resolved": f"{registry}/{p.name}/-/{tarball_name(p, version)}",
            "integrity": integrities[p.name],
            "cpu": [p.cpu],
            "license": "Apache-2.0",
            "optional": True,
            "os": [p.os],
        }
    lock = {"name": ROOT_NAME, "lockfileVersion": 3, "requires": True, "packages": packages}
    return root, lock


def lock(
    version: str, plugin_root: Path, tarballs: Path | None, registry: str, from_registry: bool
) -> None:
    integrities = {}
    for p in PLATFORMS:
        if from_registry:
            integrities[p.name] = _registry_integrity(registry, p, version)
        else:
            assert tarballs is not None
            integrities[p.name] = integrity((tarballs / tarball_name(p, version)).read_bytes())
    root, lockfile = lock_files(version, integrities, registry)
    for name, doc in (("package.json", root), ("package-lock.json", lockfile)):
        (plugin_root / name).write_text(json.dumps(doc, indent=2) + "\n")
        print(plugin_root / name)


def main(argv: list[str] | None = None) -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    pk = sub.add_parser("pack", help="package tarballs from the release assets")
    pk.add_argument("--assets", type=Path, required=True, help="telemetry-nerd-<target>, ...")
    pk.add_argument("--version", required=True)
    pk.add_argument("--out", type=Path, required=True)
    pk.add_argument("--pins", type=Path, help="dir with the pins files (default: --assets)")
    pk.add_argument("--license", type=Path, default=Path(__file__).parents[1] / "LICENSE")
    lk = sub.add_parser("lock", help="package.json + package-lock.json for the plugin root")
    lk.add_argument("--version", required=True)
    lk.add_argument("--plugin-root", type=Path, required=True)
    src = lk.add_mutually_exclusive_group(required=True)
    src.add_argument("--tarballs", type=Path, help="the dir `pack` wrote")
    src.add_argument("--from-registry", action="store_true", help="the published dist.integrity")
    lk.add_argument("--registry", default=REGISTRY)
    a = ap.parse_args(argv)
    if a.cmd == "pack":
        pack(a.assets, a.version, a.out, a.pins, a.license)
    else:
        lock(a.version, a.plugin_root, a.tarballs, a.registry.rstrip("/"), a.from_registry)


if __name__ == "__main__":
    sys.exit(main())
