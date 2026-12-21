"""Registry of public Prometheus-compatible sources (see public-sources.toml), plus the user's
own entries from `user_registry_file()` (same schema; a user entry with a built-in's name wins).

Entries are data only: nothing connects until the user (or Claude) asks by name, e.g.
`source_connect("grafana-play")`. Politeness settings travel into the SourceSpec so the
adapter's gate enforces them.
"""

from __future__ import annotations

import os
import tomllib
from pathlib import Path
from typing import Literal

from pydantic import BaseModel, ConfigDict, Field

from telemetry_nerd.model.time import parse_duration
from telemetry_nerd.sources.spec import NAME_PATTERN, Politeness, SourceSpec

REGISTRY_FILE = Path(__file__).with_name("public-sources.toml")

Backend = Literal["prometheus", "thanos", "mimir", "victoriametrics", "elasticsearch"]

GRAFANA_PROXY = "/api/datasources/proxy/uid/"


class PublicSource(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    name: str = Field(pattern=NAME_PATTERN)
    url: str
    backend: Backend
    flavor: Literal["prometheus", "victoriametrics", "elasticsearch"] = "prometheus"
    resolution_ms: int = 15_000
    politeness: Politeness
    max_range: str  # longest range for one query, e.g. "7d"
    suggested_use: str
    fixtures: str | None = None  # dir under tests/fixtures with recorded responses
    # Elasticsearch through a Grafana datasource proxy (queries go through _msearch)
    index_pattern: str | None = None
    time_field: str | None = None

    @property
    def grafana_url(self) -> str | None:
        """The Grafana base URL when `url` is a Grafana datasource proxy, else None."""
        base, sep, _ = self.url.partition(GRAFANA_PROXY)
        return base if sep else None

    def proxied_url(self, grafana: str) -> str:
        """`url` with its Grafana base replaced by `grafana` (e.g. a local copy of the same
        Grafana: same datasource uid, different host)."""
        if self.grafana_url is None:
            raise ValueError(f"{self.name!r} is not behind a Grafana datasource proxy")
        return grafana.rstrip("/") + self.url[len(self.grafana_url) :]

    @property
    def max_range_s(self) -> int:
        return parse_duration(self.max_range) // 1000

    def to_spec(self, grafana: str | None = None) -> SourceSpec:
        """The connectable spec; `grafana` overrides the Grafana base URL (see proxied_url)."""
        es = self.flavor == "elasticsearch"
        return SourceSpec(
            name=self.name,
            url=self.url if grafana is None else self.proxied_url(grafana),
            flavor=self.flavor,
            resolution_ms=None if es else self.resolution_ms,
            politeness=self.politeness.model_copy(update={"max_range_s": self.max_range_s}),
            index_pattern=self.index_pattern,
            time_field=self.time_field,
            grafana_proxy=es and self.grafana_url is not None,
        )

    def describe(self) -> dict:
        return {
            "name": self.name,
            "url": self.url,
            "backend": self.backend,
            "flavor": self.flavor,
            "resolution_ms": self.resolution_ms,
            "politeness": self.politeness.model_dump(),
            "max_range": self.max_range,
            "suggested_use": self.suggested_use,
            **({"index_pattern": self.index_pattern} if self.index_pattern else {}),
        }


def load_public_sources(path: Path = REGISTRY_FILE) -> dict[str, PublicSource]:
    raw = tomllib.loads(path.read_text())
    out: dict[str, PublicSource] = {}
    for item in raw["source"]:
        entry = PublicSource.model_validate(item)
        if entry.name in out:
            raise ValueError(f"duplicate public source {entry.name!r} in {path.name}")
        out[entry.name] = entry
    return out


def user_registry_file() -> Path:
    """$TN_SOURCES_FILE, else $XDG_CONFIG_HOME/telemetry-nerd/sources.toml (default
    ~/.config/telemetry-nerd/sources.toml). Read once, when the daemon starts."""
    if env := os.environ.get("TN_SOURCES_FILE"):
        return Path(env)
    config = os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config"
    return Path(config) / "telemetry-nerd" / "sources.toml"


def load_registry(
    builtin: Path = REGISTRY_FILE, user: Path | None = None
) -> dict[str, PublicSource]:
    """The built-in registry with the user's file over it. A missing user file is no user
    entries; a user file that does not parse or validate is an error naming it, never ignored."""
    out = load_public_sources(builtin)
    user = user_registry_file() if user is None else user
    if not user.is_file():
        return out
    try:
        return out | load_public_sources(user)
    except (tomllib.TOMLDecodeError, ValueError, KeyError) as e:
        raise ValueError(f"source registry {user}: {e}") from e


PUBLIC_SOURCES = load_registry()
