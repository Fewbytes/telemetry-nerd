"""scripts/npm_packages.py (69ix.27.1): the npm platform packages and the plugin's lockfile."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import sys
import tarfile
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location("npm_packages", ROOT / "scripts/npm_packages.py")
npm = importlib.util.module_from_spec(_spec)
sys.modules["npm_packages"] = npm  # dataclasses look the module up
_spec.loader.exec_module(npm)

TARGETS = {
    "@fewbytes/telemetry-nerd-linux-x64": ("x86_64-unknown-linux-musl", "linux", "x64"),
    "@fewbytes/telemetry-nerd-linux-arm64": ("aarch64-unknown-linux-musl", "linux", "arm64"),
    "@fewbytes/telemetry-nerd-darwin-x64": ("x86_64-apple-darwin", "darwin", "x64"),
    "@fewbytes/telemetry-nerd-darwin-arm64": ("aarch64-apple-darwin", "darwin", "arm64"),
}


@pytest.fixture
def assets(tmp_path: Path) -> Path:
    d = tmp_path / "assets"
    d.mkdir()
    for b in npm.BINARIES:
        lines = []
        for target, _, _ in TARGETS.values():
            body = f"{b} for {target}\n".encode()
            (d / f"{b}-{target}").write_bytes(body)
            lines.append(f"1.2.3 {target} {hashlib.sha256(body).hexdigest()}")
        (d / f"{b}.pins").write_text("\n".join(lines) + "\n")
    return d


def _pack(assets: Path, out: Path) -> None:
    npm.pack(assets, "1.2.3", out, None, ROOT / "LICENSE")


def test_the_platform_mapping_is_the_release_targets():
    got = {p.name: (p.target, p.os, p.cpu) for p in npm.PLATFORMS}
    assert got == TARGETS


def test_pack_builds_one_package_per_platform_with_the_release_bytes(assets, tmp_path):
    out = tmp_path / "out"
    _pack(assets, out)
    for name, (target, os_, cpu) in TARGETS.items():
        with tarfile.open(out / f"{name.split('/')[1]}-1.2.3.tgz") as tar:
            members = {m.name: m for m in tar.getmembers()}
            assert set(members) == {
                "package/package.json",
                "package/README.md",
                "package/LICENSE",
                "package/bin/telemetry-nerd",
                "package/bin/tn-shell",
            }
            manifest = json.load(tar.extractfile("package/package.json"))
            for b in npm.BINARIES:
                m = members[f"package/bin/{b}"]
                assert m.mode == 0o755
                assert tar.extractfile(m).read() == (assets / f"{b}-{target}").read_bytes()
        assert manifest["name"] == name and manifest["version"] == "1.2.3"
        assert (manifest["os"], manifest["cpu"]) == ([os_], [cpu])
        # nothing runs at install and nothing is linked onto PATH
        assert "scripts" not in manifest and "bin" not in manifest
        assert manifest["license"] == "Apache-2.0"


def test_pack_is_deterministic(assets, tmp_path):
    _pack(assets, tmp_path / "a")
    _pack(assets, tmp_path / "b")
    for f in (tmp_path / "a").iterdir():
        assert f.read_bytes() == (tmp_path / "b" / f.name).read_bytes()


def test_pack_refuses_an_asset_that_does_not_match_its_pin(assets, tmp_path):
    (assets / "tn-shell-aarch64-apple-darwin").write_bytes(b"tampered")
    with pytest.raises(SystemExit, match="tn-shell-aarch64-apple-darwin: sha256"):
        _pack(assets, tmp_path / "out")


def test_pack_refuses_pins_of_another_version(assets, tmp_path):
    with pytest.raises(SystemExit, match="not 9.9.9"):
        npm.pack(assets, "9.9.9", tmp_path / "out", None, ROOT / "LICENSE")


def test_lock_writes_a_package_json_and_lockfile_claude_code_installs(assets, tmp_path):
    out, root = tmp_path / "out", tmp_path / "plugin"
    root.mkdir()
    _pack(assets, out)
    npm.lock("1.2.3", root, out, npm.REGISTRY, from_registry=False)
    pkg = json.loads((root / "package.json").read_text())
    lock = json.loads((root / "package-lock.json").read_text())
    deps = {name: "1.2.3" for name in TARGETS}
    assert pkg["optionalDependencies"] == deps and pkg["private"] is True
    assert "dependencies" not in pkg and "scripts" not in pkg
    # Claude Code: lockfileVersion 2 or 3, the same dependencies in both files, exact registry
    # versions over https
    assert lock["lockfileVersion"] == 3
    assert lock["packages"][""]["optionalDependencies"] == deps
    for name, (_, os_, cpu) in TARGETS.items():
        entry = lock["packages"][f"node_modules/{name}"]
        tgz = (out / f"{name.split('/')[1]}-1.2.3.tgz").read_bytes()
        assert entry["integrity"] == npm.integrity(tgz)
        assert (
            entry["resolved"]
            == f"https://registry.npmjs.org/{name}/-/{name.split('/')[1]}-1.2.3.tgz"
        )
        assert (entry["version"], entry["optional"]) == ("1.2.3", True)
        assert (entry["os"], entry["cpu"]) == ([os_], [cpu])


def test_integrity_is_npm_sha512_base64():
    assert npm.integrity(b"x") == (
        "sha512-pKvURIxJVi2CgRXROh/M6pJ/UrTVRZKX+LQ+QtqJI4vBNibkPcs43bCCSIkn7JBPtCBXRDmD6IWFF51QVRr+Yg=="
    )
