"""Y-views: switchable y ranges for time-series panels (spec §6.2; bead 2as.17).

Pure: no I/O. 2as.10 adds `reference` and `semantic` to YMode through this same model."""

from __future__ import annotations

from typing import Literal

from pydantic import BaseModel, ConfigDict, Field, model_validator

YMode = Literal[
    "auto",
    "zero",
    "data",
    "reference",
    "semantic",
    "meaningful",
    "band",
    "log",
    "indexed",
    "typical",
]
MAX_SUGGESTIONS = 4


class YView(BaseModel):
    model_config = ConfigDict(extra="forbid", str_strip_whitespace=True)
    mode: YMode
    label: str = Field(min_length=1, max_length=40)
    reason: str | None = Field(default=None, max_length=160)
    lo: float | None = Field(default=None, allow_inf_nan=False)
    hi: float | None = Field(default=None, allow_inf_nan=False)
    baseline: Literal["window", "previous", "week"] | None = None  # indexed views only
    id: str | None = None  # "v1".. for suggestions
    author: Literal["claude", "user"] = "user"

    @model_validator(mode="after")
    def _shape(self) -> YView:
        if self.reason is not None and "\n" in self.reason:
            raise ValueError("reason must be one line")
        if self.mode == "band":
            if self.lo is None or self.hi is None or not self.lo < self.hi:
                raise ValueError("band views need finite lo < hi")
        elif self.lo is not None or self.hi is not None:
            raise ValueError("lo/hi are only for band views")
        if (self.mode == "indexed") != (self.baseline is not None):
            raise ValueError(
                "indexed views need a baseline (window, previous or week); other views take none"
            )
        if self.author == "claude" and not self.reason:
            raise ValueError("a suggested view needs a one-line reason")
        return self
