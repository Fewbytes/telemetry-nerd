"""The compute protocol (spec docs/superpowers/specs/2026-12-24-rust-daemon-python-compute-design.md
section 2): JSON-RPC 2.0, one JSON object per line, over a Unix socketpair.

Messages are msgspec Structs (user rule: msgspec or orjson, never the stdlib json module). The
envelope and every method's params are strict (unknown fields refused); results are loose (`value`
is free JSON) until the model port (spec 4.4). The params schema is written to
`compute.schema.json` beside this module; its sha256 is the handshake's `schema` (spec 2.5). A
unit test fails when the committed file and the structs drift apart.

Stdlib + msgspec only at import: `telemetry-nerd-compute --version --json` imports this module and
must not import numpy (spec 2.5, the cheap probe)."""

from __future__ import annotations

import hashlib
from pathlib import Path
from typing import Any, Literal

import msgspec

PROTOCOL = 1
PACKAGE = "telemetry-nerd-compute"
SCHEMA_FILE = Path(__file__).with_name("compute.schema.json")

# JSON-RPC error codes (2.0 reserves -32768..-32000; LSP's RequestCancelled is -32800)
PARSE_ERROR = -32700
INVALID_REQUEST = -32600
METHOD_NOT_FOUND = -32601
INVALID_PARAMS = -32602
INTERNAL_ERROR = -32603
CANCELLED = -32800
#: a handler refused or failed: data.kind says how (refused, not_found, cancelled, internal)
HANDLER_ERROR = -32000

#: error kinds (spec 2.6): `refused` text is passed through verbatim as the tool error
ErrorKind = Literal["refused", "not_found", "cancelled", "internal"]


class Strict(msgspec.Struct, forbid_unknown_fields=True, omit_defaults=True):
    pass


# --- envelope ----------------------------------------------------------------------------------


class Input(Strict):
    """A dataset handle the daemon already exported (spec 3.3): a directory in the exchange
    format (`<id>.meta.json`, `<id>.arrow`, `<id>.series.arrow`, `<id>.columns.arrow`)."""

    dir: str


class Output(Strict):
    """A table compute wrote for the daemon to ingest (spec 2.6 `outputs`)."""

    name: str
    dir: str


class FactsWire(Strict):
    """charts.name_facts.Facts as the daemon resolved it from the catalog."""

    unit: str | None = None
    type: str | None = None
    unit_provenance: str | None = None
    statistic: str | None = None


class ProfileWire(Strict):
    """An operating profile as stored (spec 2.6 `args.profile`), and its hourly history as one
    more input handle (None: the history is not cached)."""

    id: str
    json: dict[str, Any]
    hourly: str | None = None


class Context(Strict):
    """What the sync half used to look up through a callable, resolved by the daemon before the
    call (spec 2.6: zero callbacks). Every key the compute side reads is here or absent on
    purpose: absent facts fall back to the name rules (as catalog_facts does without claims)."""

    #: source -> metric -> catalog facts (only metrics the catalog has claims for)
    facts: dict[str, dict[str, FactsWire]] = {}
    #: metas of the inputs' ancestors that are not inputs (the uncertainty walk reads them)
    metas: dict[str, dict[str, Any]] = {}
    #: dataset -> its live-sibling dataset (born counters), None: none
    siblings: dict[str, str | None] = {}
    #: dataset -> (numerator, denominator) datasets of a ratio over a born counter
    ratios: dict[str, list[str] | None] = {}
    #: dataset -> its fetched earlier history (the departure test's longer baseline)
    history: dict[str, str | None] = {}
    #: the operating profile of the judged expression, when one is cached
    profile: ProfileWire | None = None
    #: the cached profile's seasonal periods (compare_seasonal's `profile_period`)
    profile_period: list[str] = []


class Params(Strict):
    inputs: dict[str, Input] = {}
    out_dir: str | None = None
    now_ms: int | None = None
    ctx: Context = msgspec.field(default_factory=Context)
    args: dict[str, Any] = {}


# --- per-method args (strict) ------------------------------------------------------------------


class SpectrumArgs(Strict):
    dataset: str
    top: int = 3
    min_period_ms: int | None = None
    max_period_ms: int | None = None


class DiagnosticsArgs(Strict):
    dataset: str
    start_ms: int | None = None
    end_ms: int | None = None
    ref: dict[str, Any] | None = None


class SeasonalArgs(Strict):
    dataset: str
    cfg: dict[str, Any]


class SeasonalDistArgs(Strict):
    dataset: str
    plan: dict[str, Any]
    threshold: float | None = None


class FleetArgs(Strict):
    dataset: str
    by: list[str] | None = None
    scale: str = "auto"
    normalise: str = "none"
    band_window: int | None = None


class FilterArgs(Strict):
    dataset: str
    kind: str
    period_ms: int
    reason: str
    period_hi_ms: int | None = None


class LittlesArgs(Strict):
    cfg: dict[str, Any]


class VerdictArgs(Strict):
    job: dict[str, Any]


class ProfileComputeArgs(Strict):
    history: str
    start_ms: int
    end_ms: int
    step_ms: int
    extremes: bool
    kind: str
    tz: str = "UTC"


class ProfileReferenceArgs(Strict):
    dataset: str


class PanelAnalysisArgs(Strict):
    dataset: str
    layer: dict[str, Any]
    width_px: int = 800


class PanelFilterArgs(Strict):
    panel: dict[str, Any]
    dataset: str
    width_px: int
    labels: dict[str, Any]


class PanelMarginalArgs(Strict):
    spec: dict[str, Any]
    dataset: str


class NormalSeries(Strict):
    labels: dict[str, str]
    range: dict[str, Any]
    seasonal: dict[str, Any] | None = None


class NormalProfile(Strict):
    """What the normal band reads of an operating profile (`panel_payloads.normal_payload`)."""

    extremes: bool
    stale: bool
    series: list[NormalSeries]


class PanelNormalArgs(Strict):
    series: list[dict[str, Any]]
    step_ms: int
    window: str
    profile: NormalProfile | None = None


#: the fourteen model methods (spec 2.7) and their args
METHODS: dict[str, type[Strict]] = {
    "panel.analysis": PanelAnalysisArgs,
    "panel.filter": PanelFilterArgs,
    "panel.marginal": PanelMarginalArgs,
    "panel.normal": PanelNormalArgs,
    "spectrum.summary": SpectrumArgs,
    "diagnostics.summary": DiagnosticsArgs,
    "seasonal.summary": SeasonalArgs,
    "seasonal_dist.compare": SeasonalDistArgs,
    "fleet.summary": FleetArgs,
    "signal.filter": FilterArgs,
    "littles.summary": LittlesArgs,
    "verdict.judge": VerdictArgs,
    "profile.compute": ProfileComputeArgs,
    "profile.reference": ProfileReferenceArgs,
}
LIFECYCLE = ("ping", "shutdown")


# --- messages ----------------------------------------------------------------------------------


class Request(msgspec.Struct, omit_defaults=True):
    method: str
    id: int | str | None = None  # None: a notification
    params: msgspec.Raw = msgspec.Raw(b"null")
    jsonrpc: str = "2.0"


class ErrorData(msgspec.Struct, omit_defaults=True):
    kind: ErrorKind
    #: the exception class, so the daemon can raise the same one (NotApplicable, NotFound, ...)
    type: str = "ValueError"
    #: extra attributes of that exception (NotApplicable.condition)
    extra: dict[str, Any] | None = None


class Error(msgspec.Struct, omit_defaults=True):
    code: int
    message: str
    data: ErrorData | None = None


class Result(msgspec.Struct, omit_defaults=True):
    value: Any = None
    outputs: list[Output] = []
    notes: list[str] = []
    #: evidence statistics the handler recorded; the daemon records them in its store
    statistics: list[dict[str, Any]] = []


class Response(msgspec.Struct, omit_defaults=True):
    id: int | str | None
    result: Any = None
    error: Error | None = None
    jsonrpc: str = "2.0"


class Message(msgspec.Struct, omit_defaults=True):
    """Any message, as read off the socket: a request, notification or response."""

    jsonrpc: str = "2.0"
    id: int | str | None = None
    method: str | None = None
    params: msgspec.Raw = msgspec.Raw(b"null")
    result: msgspec.Raw = msgspec.Raw(b"null")
    error: Error | None = None


class Hello(msgspec.Struct, omit_defaults=True):
    protocol: int
    package: str
    version: str
    schema: str
    methods: list[str]
    python: str
    commit: str | None = None
    numpy: str | None = None
    polars: str | None = None
    tier2: bool = False
    pid: int | None = None


# --- codec -------------------------------------------------------------------------------------


def _enc_hook(obj: Any) -> Any:
    """numpy scalars and arrays (duck-typed: this module never imports numpy), sets, paths."""
    item = getattr(obj, "item", None)
    tolist = getattr(obj, "tolist", None)
    if tolist is not None and getattr(obj, "ndim", 0):
        return tolist()
    if item is not None:
        return item()
    if isinstance(obj, (set, frozenset)):
        return sorted(obj)
    if isinstance(obj, Path):
        return str(obj)
    raise NotImplementedError(f"cannot encode {type(obj).__name__}")


_encoder = msgspec.json.Encoder(enc_hook=_enc_hook)
_message = msgspec.json.Decoder(Message)
_any = msgspec.json.Decoder()


def encode(msg: Any) -> bytes:
    """One message as one line (the trailing newline frames it)."""
    return _encoder.encode(msg) + b"\n"


def decode_message(line: bytes) -> Message:
    return _message.decode(line)


def decode_any(raw: bytes | msgspec.Raw) -> Any:
    return _any.decode(raw)


def decode_as[T](raw: bytes | msgspec.Raw | dict, typ: type[T]) -> T:
    if isinstance(raw, dict):
        return msgspec.convert(raw, typ)
    return msgspec.json.decode(raw, type=typ)


def to_builtins(obj: Any) -> Any:
    return msgspec.to_builtins(obj, enc_hook=_enc_hook)


def request(id_: int, method: str, params: Any) -> bytes:
    return encode({"jsonrpc": "2.0", "id": id_, "method": method, "params": params})


def notification(method: str, params: Any) -> bytes:
    return encode({"jsonrpc": "2.0", "method": method, "params": params})


# --- schema ------------------------------------------------------------------------------------


def schema_document() -> dict:
    """The JSON Schema of the envelope and every method's args (results are free JSON)."""
    names = sorted(METHODS)
    _, defs = msgspec.json.schema_components(
        [Params, Hello, Response, *(METHODS[n] for n in names)],
        ref_template="#/$defs/{name}",
    )
    return {
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "telemetry-nerd compute protocol",
        "protocol": PROTOCOL,
        "methods": {n: {"args": {"$ref": f"#/$defs/{METHODS[n].__name__}"}} for n in names},
        "lifecycle": list(LIFECYCLE),
        "$defs": defs,
    }


def render_schema() -> bytes:
    return (
        msgspec.json.format(msgspec.json.encode(schema_document(), order="sorted"), indent=2)
        + b"\n"
    )


def schema_hash() -> str:
    """sha256 of the committed schema file (spec 4.4): both sides build it in."""
    return "sha256:" + hashlib.sha256(SCHEMA_FILE.read_bytes()).hexdigest()
