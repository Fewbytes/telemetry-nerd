"""Applicability conditions (principle 19): what a model checked before it ran."""

from __future__ import annotations

from dataclasses import dataclass


@dataclass(frozen=True)
class Condition:
    """An applicability condition a model checked before it ran (principle 19). `met` None:
    not testable here (listed, never a reason for insufficient data)."""

    name: str
    required: str
    observed: str
    met: bool | None
