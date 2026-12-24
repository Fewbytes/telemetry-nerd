from pathlib import Path

from telemetry_nerd import config
from telemetry_nerd.config import Settings


def test_ui_dir_prefers_bundled_wheel_assets(tmp_path, monkeypatch):
    (tmp_path / "index.html").write_text("x")
    monkeypatch.setattr(config, "_BUNDLED_UI", tmp_path)
    assert Settings().ui_dir == tmp_path


def test_ui_dir_falls_back_to_repo_checkout(tmp_path, monkeypatch):
    monkeypatch.setattr(config, "_BUNDLED_UI", tmp_path / "missing")
    assert Settings().ui_dir == config._REPO_UI


def test_host_from_env_and_wildcard_bind_advertises_loopback(monkeypatch):
    monkeypatch.setenv("TN_HOST", "0.0.0.0")
    s = Settings.from_env()
    assert s.host == "0.0.0.0"
    assert s.ui_url == "http://127.0.0.1:7070"
    assert isinstance(s.data_dir, Path)


def test_public_url_from_env_overrides_host_and_port(monkeypatch):
    # a front (the Rust shell, 69ix.9) serves the daemon on its own port: links name the front
    monkeypatch.setenv("TN_PORT", "41234")
    monkeypatch.setenv("TN_PUBLIC_URL", "http://127.0.0.1:7070/")
    s = Settings.from_env()
    assert s.port == 41234
    assert s.ui_url == s.daemon_url == "http://127.0.0.1:7070"


def test_public_url_unset_keeps_host_and_port(monkeypatch):
    monkeypatch.delenv("TN_PUBLIC_URL", raising=False)
    monkeypatch.setenv("TN_PORT", "41234")
    assert Settings.from_env().ui_url == "http://127.0.0.1:41234"


def test_allowed_hosts_extend_from_env(monkeypatch):
    monkeypatch.setenv("TN_ALLOWED_HOSTS", "tn.example.com, ,10.0.0.5")
    hosts = Settings.from_env().allowed_hosts
    assert hosts[-2:] == ["tn.example.com", "10.0.0.5"]
    assert "127.0.0.1" in hosts
