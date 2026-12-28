"""The golden session `threads_off` (69ix.42, 69ix.39), TN_COMPUTE=off: annotations (the tool
and the routes), user threads (anchored on panels, annotations, hypotheses and gaps, refused
anchors, messages, Claude's replies, a reply to a thread of another workspace after a switch),
the focus, suggested y views and overlay switches. Self-contained: its own ids."""

from __future__ import annotations

from typing import Any

from tests.blackbox.golden import FROZEN_NOW_MS, Session, missing

NOW = FROZEN_NOW_MS
MIN = 60_000
HOUR = 3_600_000


def _get(obj: Any, *keys: str) -> Any:
    for k in keys:
        if not isinstance(obj, dict):
            return None
        obj = obj.get(k)
    return obj


def _panel(out: Any) -> str | None:
    p = _get(out, "panel")
    return p.get("id") if isinstance(p, dict) else p


async def run_threads_off(s: Session) -> None:
    out = await s.tool(
        "workspace_create",
        {"title": "Why did latency dip?", "question": "what happened at 22:30?"},
        id="workspace_create",
    )
    home = _get(out, "workspace", "id") or missing("w")
    out = await s.tool(
        "query",
        {"expr": "tn_demo_latency_seconds", "start": "now-3h", "end": "now-5m", "step": "1m"},
        id="query",
    )
    out = await s.tool(
        "show", {"dataset": _get(out, "dataset") or missing("d"), "question": "Is latency stable?"},
        id="show",
    )  # fmt: skip
    line = _panel(out) or missing("p")
    ts = [NOW - 3 * HOUR + i * MIN for i in range(30)]
    out = await s.tool(
        "plot_data",
        {
            "question": "Queue depth?",
            "unit": "jobs",
            "series": [{"label": "q", "ts": ts, "values": [3 + (i % 5) for i in range(30)]}],
        },
        id="plot_data-line",
    )
    plot = _panel(out) or line
    out = await s.tool(
        "plot_data",
        {"question": "Errors by service?", "kind": "bar", "labels": ["api", "db"], "data": [4, 9]},
        id="plot_data-bar",
    )
    bar = _panel(out) or line

    # annotate: every kind, and every refusal
    ann: dict[str, str] = {}
    for key, args in (
        ("event", {"kind": "event", "at": "now-90m", "label": "deploy"}),
        ("region", {"kind": "region", "panel": line, "at": "now-100m", "until": "now-95m",
                    "label": "incident"}),
        ("threshold", {"kind": "threshold", "panel": plot, "value": 6, "label": "limit"}),
        ("band", {"kind": "band", "value": 1, "value_hi": 2.5}),
        ("note", {"kind": "note", "panel": line, "label": "cache warmed here"}),
        ("epoch", {"kind": "event", "at": str(NOW - 30 * MIN)}),
        ("iso", {"kind": "event", "at": "2026-01-04T22:30:00+00:00", "label": "iso"}),
    ):  # fmt: skip
        out = await s.tool("annotate", args, id=f"annotate-{key}")
        if (a := _get(out, "annotation", "id")) is not None:
            ann[key] = a
    for key, args in (
        ("event-no-at", {"kind": "event"}),
        ("region-backwards", {"kind": "region", "at": "now-90m", "until": "now-95m"}),
        ("threshold-no-value", {"kind": "threshold"}),
        ("band-inverted", {"kind": "band", "value": 3, "value_hi": 1}),
        ("note-no-panel", {"kind": "note", "label": "x"}),
        ("note-blank-label", {"kind": "note", "panel": line, "label": "  "}),
        ("bad-kind", {"kind": "arrow", "at": "now"}),
        ("bad-time", {"kind": "event", "at": "soon"}),
        ("bad-until", {"kind": "region", "at": "now-1h", "until": "later"}),
        ("missing-panel", {"kind": "event", "panel": missing("p"), "at": "now"}),
        ("no-kind", {"at": "now"}),
        ("extra", {"kind": "event", "at": "now", "colour": "red"}),
        ("bad-value", {"kind": "threshold", "value": "high"}),
    ):
        await s.tool("annotate", args, id=f"annotate-{key}")

    # the annotation routes
    out = await s.post(
        "/api/annotations",
        body={"kind": "event", "t_start_ms": NOW - 20 * MIN, "label": "user note"},
        id="api-annotation-create",
    )
    user_ann = _get(out, "id") or missing("a")
    for key, body in (
        ("band", {"kind": "band", "panel": plot, "value": 2, "value_hi": 4, "links": [line]}),
        ("string-ms", {"kind": "event", "t_start_ms": str(NOW - 10 * MIN)}),
    ):
        await s.post("/api/annotations", body=body, id=f"api-annotation-create-{key}")
    for key, body in (
        ("invalid", {"kind": "event"}),
        ("bad-kind", {"kind": "arrow", "t_start_ms": NOW}),
        ("extra", {"kind": "event", "t_start_ms": NOW, "author": "me"}),
        ("bad-types", {"kind": "band", "value": "x", "value_hi": None, "links": "p1"}),
        ("float-ms", {"kind": "event", "t_start_ms": NOW + 0.5}),
        ("missing-panel", {"kind": "event", "panel": missing("p"), "t_start_ms": NOW}),
        ("not-object", [1, 2]),
    ):
        await s.post("/api/annotations", body=body, id=f"api-annotation-create-{key}")
    r = "/api/annotations/{id}/delete"
    await s.post(f"/api/annotations/{user_ann}/delete", r, body={}, id="api-annotation-delete")
    await s.post(
        f"/api/annotations/{user_ann}/delete", r, body={}, id="api-annotation-delete-again"
    )
    await s.post(
        f"/api/annotations/{missing('a')}/delete", r, body={}, id="api-annotation-delete-missing"
    )

    # threads: the anchors a thread may have, and the refused ones
    out = await s.tool(
        "hypothesis_create", {"statement": "a cold cache slowed the requests"}, id="hypothesis"
    )
    hyp = _get(out, "hypothesis") or missing("h")
    out = await s.tool(
        "gap_create",
        {"missing_signal": "cache hit ratio", "needed_for": "whether the cache was cold"},
        id="gap",
    )
    gap = _get(out, "gap") or missing("g")
    threads: dict[str, str] = {}
    sel = {"start_ms": NOW - 100 * MIN, "end_ms": NOW - 90 * MIN}
    for key, body in (
        ("plain", {"text": "why the dip?"}),
        ("panel", {"text": "  what is this spike?  ", "anchor": line, "selection": sel}),
        ("annotation", {"text": "is this the deploy?", "anchor": ann.get("event", missing("a"))}),
        ("hypothesis", {"text": "how would we know?", "anchor": hyp}),
        ("gap", {"text": "can we get it?", "anchor": gap, "selection": None}),
    ):
        out = await s.post("/api/threads", body=body, id=f"api-thread-create-{key}")
        if (t := _get(out, "id")) is not None:
            threads[key] = t
    for key, body in (
        ("finding", {"text": "?", "anchor": missing("f")}),
        ("code", {"text": "?", "anchor": missing("c")}),
        ("missing-panel", {"text": "?", "anchor": missing("p")}),
        ("missing-gap", {"text": "?", "anchor": missing("g")}),
        ("bad-prefix", {"text": "?", "anchor": "x1"}),
        ("no-digits", {"text": "?", "anchor": "p"}),
        ("empty-anchor", {"text": "?", "anchor": ""}),
        ("anchor-type", {"text": "?", "anchor": 5}),
        ("blank", {"text": "   "}),
        ("no-text", {"anchor": line}),
        ("text-type", {"text": 3}),
        ("selection-backwards", {"text": "?", "selection": {"start_ms": NOW, "end_ms": NOW - MIN}}),
        ("selection-extra", {"text": "?", "selection": {**sel, "tz": "UTC"}}),
        ("selection-type", {"text": "?", "selection": "last hour"}),
        ("selection-missing", {"text": "?", "selection": {"start_ms": NOW}}),
    ):
        await s.post("/api/threads", body=body, id=f"api-thread-create-{key}")
    plain = threads.get("plain", missing("t"))
    rm = "/api/threads/{id}/messages"
    await s.post(f"/api/threads/{plain}/messages", rm, body={"text": "around 22:30"},
                 id="api-thread-message")  # fmt: skip
    await s.post(f"/api/threads/{plain}/messages", rm, body={"text": ""},
                 id="api-thread-message-empty")  # fmt: skip
    await s.post(f"/api/threads/{plain}/messages", rm, body={}, id="api-thread-message-no-text")
    await s.post(f"/api/threads/{missing('t')}/messages", rm, body={"text": "?"},
                 id="api-thread-message-missing")  # fmt: skip
    await s.tool("workspace_get", id="workspace_get-open")
    await s.tool("reply", {"thread": plain, "text": "the cache was cold"}, id="reply")
    await s.tool("reply", {"thread": plain, "text": "  "}, id="reply-empty")
    await s.tool("reply", {"thread": missing("t"), "text": "?"}, id="reply-missing")
    await s.tool("reply", {"thread": plain}, id="reply-no-text")
    await s.tool("workspace_get", id="workspace_get-replied")

    # another workspace: the reply joins its thread's workspace; a tab showing the other one
    # cannot post to (or delete in) the first one's objects (409, naming where they are)
    out = await s.tool("workspace_create", {"title": "Elsewhere"}, id="workspace_create-other")
    other = _get(out, "workspace", "id") or missing("w")
    panel_thread = threads.get("panel", plain)
    await s.tool(
        "reply", {"thread": panel_thread, "text": "a GC pause"}, id="reply-other-workspace"
    )
    await s.post(f"/api/threads/{panel_thread}/messages", rm, body={"text": "sure?"},
                 id="api-thread-message-other-workspace")  # fmt: skip
    await s.post(f"/api/annotations/{ann.get('event', missing("a"))}/delete", r, body={},
                 id="api-annotation-delete-other-workspace")  # fmt: skip
    await s.post("/api/threads", body={"text": "here?", "anchor": line},
                 id="api-thread-create-other-workspace")  # fmt: skip
    await s.tool("workspace_get", id="workspace_get-other")
    await s.get("/api/workspace", id="api-workspace-other")
    await s.tool("workspace_switch", {"id": home}, id="workspace_switch-home")
    await s.tool("workspace_switch", {"id": other}, id="workspace_switch-other")
    await s.tool("workspace_switch", {"id": home}, id="workspace_switch-back")

    # focus
    for key, body in (
        ("ok", {"start_ms": NOW - 2 * HOUR, "end_ms": NOW - HOUR}),
        ("backwards", {"start_ms": NOW - HOUR, "end_ms": NOW - 2 * HOUR}),
        ("missing", {"start_ms": NOW}),
        ("extra", {"start_ms": NOW - HOUR, "end_ms": NOW, "panel": line}),
        ("strings", {"start_ms": "1", "end_ms": "x"}),
    ):
        await s.post("/api/focus", body=body, id=f"api-focus-{key}")

    # suggested y views
    async def suggest(key: str, args: dict) -> None:
        await s.tool("suggest_y_view", args, id=f"suggest_y_view-{key}")

    why = "the dip squashes the rest"
    for key, args in (
        ("data", {"mode": "data", "label": "fit the wiggles", "reason": why}),
        ("zero", {"mode": "zero", "label": "from zero", "reason": "how big is the dip"}),
        ("band", {"mode": "band", "label": "core", "reason": why, "lo": 0.05, "hi": 0.3}),
        ("same-label", {"mode": "log", "label": "core", "reason": "two decades"}),
        ("indexed-window", {"mode": "indexed", "label": "own mean", "reason": why,
                            "baseline": "window"}),
        ("fifth", {"mode": "meaningful", "label": "low n out", "reason": why}),
        ("replace", {"mode": "indexed", "label": "vs before", "reason": why,
                     "baseline": "previous", "replace": True}),
        ("indexed-week", {"mode": "indexed", "label": "vs last week", "reason": why,
                          "baseline": "week"}),
        ("semantic", {"mode": "semantic", "label": "natural", "reason": why}),
        ("band-outside", {"mode": "band", "label": "far", "reason": why, "lo": 100, "hi": 200}),
    ):  # fmt: skip
        await suggest(key, {"panel": line, **args})
    for key, args in (
        ("band-no-hi", {"mode": "band", "label": "b", "reason": why, "lo": 1}),
        ("lo-not-band", {"mode": "data", "label": "b", "reason": why, "lo": 1}),
        ("indexed-no-baseline", {"mode": "indexed", "label": "b", "reason": why}),
        ("baseline-not-indexed", {"mode": "zero", "label": "b", "reason": why,
                                  "baseline": "window"}),
        ("bad-baseline", {"mode": "indexed", "label": "b", "reason": why, "baseline": "year"}),
        ("bad-mode", {"mode": "sideways", "label": "b", "reason": why}),
        ("long-label", {"mode": "zero", "label": "x" * 41, "reason": why}),
        ("blank-label", {"mode": "zero", "label": "   ", "reason": why}),
        ("no-reason", {"mode": "zero", "label": "b", "reason": ""}),
        ("two-lines", {"mode": "zero", "label": "b", "reason": "one\ntwo"}),
        ("long-reason", {"mode": "zero", "label": "b", "reason": "r" * 161}),
        ("typical", {"mode": "typical", "label": "b", "reason": why}),
        ("reference", {"mode": "reference", "label": "b", "reason": why}),
        ("missing-reason", {"mode": "zero", "label": "b"}),
    ):  # fmt: skip
        await suggest(key, {"panel": line, **args})
    await suggest("bar", {"panel": bar, "mode": "data", "label": "b", "reason": why})
    await suggest(
        "missing-panel", {"panel": missing("p"), "mode": "data", "label": "b", "reason": why}
    )
    await suggest("plot", {"panel": plot, "mode": "zero", "label": "from zero", "reason": why})
    await suggest(
        "plot-previous",
        {"panel": plot, "mode": "indexed", "label": "b", "reason": why, "baseline": "previous"},
    )
    await suggest(
        "missing-previous",
        {
            "panel": missing("p"),
            "mode": "indexed",
            "label": "b",
            "reason": why,
            "baseline": "previous",
        },
    )

    # overlays
    async def overlays(key: str, args: dict) -> None:
        await s.tool("set_overlays", args, id=f"set_overlays-{key}")

    for key, args in (
        ("nothing", {}),
        ("limit-off", {"limit": False}),
        ("ghost", {"ghost": True}),
        ("ghost-off-limit-on", {"ghost": False, "limit": True}),
        ("normal", {"normal": True}),
        ("normal-off", {"normal": False}),
        ("ghost-again", {"ghost": True, "limit": False}),
    ):
        await overlays(key, {"panel": line, **args})
    await overlays("plot-limit", {"panel": plot, "limit": True})
    await overlays("plot-ghost", {"panel": plot, "ghost": True})
    await overlays("bar", {"panel": bar, "limit": True})
    await overlays("missing", {"panel": missing("p"), "limit": True})
    await overlays("missing-ghost", {"panel": missing("p"), "ghost": True})
    await overlays("no-panel", {"limit": True})

    # the marginal route: turning it off needs no compute
    rmg = "/api/panels/{id}/marginal"
    for key, pid, body in (
        ("off-empty", line, None),
        ("off", line, {"reference": None}),
        ("previous", line, {"reference": "previous"}),
        ("bad-reference", line, {"reference": 5}),
        ("bar", bar, {}),
        ("missing", missing("p"), {}),
    ):
        await s.post(f"/api/panels/{pid}/marginal", rmg, body=body, id=f"api-marginal-{key}")

    await s.get("/api/workspace", id="api-workspace")
    await s.tool("workspace_get", id="workspace_get")
    await s.tool("workspace_activity", id="workspace_activity")
    await s.tool("workspace_activity", {"since": 0}, id="workspace_activity-all")
    await s.get("/api/events", params={"since": "0"}, id="events")
