import asyncio
import json

import pyarrow as pa
import pytest

from telemetry_nerd.channel.format import describe_event
from telemetry_nerd.charts.yview import YView
from telemetry_nerd.model.errors import NotFound
from telemetry_nerd.model.series import BUCKET_SCHEMA, FetchResult
from telemetry_nerd.workspace.models import AnnotationIn, FindingIn, GapIn, GroupRole, TimeSpan

from .fakes import NOW, FakeSource, make_service
from .test_service import HoleySource


def scope():
    return {
        "source": "default",
        "selector": "up",
        "step": "1m",
        "aggregation": "avg",
        "time_range": {"start_ms": NOW - 3_600_000, "end_ms": NOW},
    }


def finding_in(svc, dataset="d1", **kw):
    ev = [
        {
            "kind": "statistic",
            "dataset": dataset,
            "name": "n",
            "value": 1.0,
            "exact": True,
            "method": "count",
        }
    ]
    return FindingIn(claim="p99 doubled", scope=scope(), evidence=ev, **kw)


@pytest.fixture
def svc(tmp_path):
    return make_service(tmp_path)


@pytest.fixture
def panel(svc):
    """A real dataset d1 and panel p1."""
    asyncio.run(svc.query("up", start="now-1h", end="now"))
    return svc.show("d1", "why?").panel


def events(svc, since=0):
    return svc.log.since(since)


def test_annotate_by_user_is_intentional_and_unknown_panel_rejected(svc, panel):
    a = svc.ws.annotate(AnnotationIn(kind="note", panel=panel.id, label="hi"), "user")
    e = events(svc)[-1]
    assert (e.type, e.object_id, e.klass, e.actor) == (
        "annotation.created",
        a.id,
        "intentional",
        "user",
    )
    assert e.payload == {"kind": "note", "panel": panel.id, "label": "hi"}
    before = svc.log.last_seq
    with pytest.raises(NotFound, match="p99"):
        svc.ws.annotate(AnnotationIn(kind="note", panel="p99", label="x"), "user")
    assert svc.log.last_seq == before


def test_delete_annotation_soft_and_event(svc, panel):
    a = svc.ws.annotate(AnnotationIn(kind="note", panel=panel.id, label="hi"), "user")
    d = svc.ws.delete_annotation(a.id, "user")
    assert d.deleted
    assert events(svc)[-1].type == "annotation.deleted"
    assert events(svc)[-1].payload == {}
    assert svc.ws.snapshot()["annotations"] == []


def test_finding_unknown_dataset_and_answers_panel(svc, panel):
    before = svc.log.last_seq
    with pytest.raises(NotFound, match="dataset d9"):
        svc.ws.finding_create(finding_in(svc, "d9"), "claude")
    with pytest.raises(NotFound, match="p99"):
        svc.ws.finding_create(finding_in(svc, answers_panel="p99"), "claude")
    assert svc.log.last_seq == before

    f = svc.ws.finding_create(finding_in(svc, answers_panel=panel.id), "claude")
    p = svc.workspace.get_panel(panel.id)
    assert p.status == "answered" and p.answered_by == f.id
    evs = events(svc, before)
    assert [e.type for e in evs] == ["finding.created", "panel.answered"]
    assert [e.klass for e in evs] == ["internal", "internal"]
    assert evs[1].object_id == panel.id and evs[1].payload == {"finding": f.id}
    assert evs[0].payload == {
        "claim": "p99 doubled",
        "hypotheses": [],
        "answers_panel": panel.id,
    }


def test_finding_missing_refs_rejected(svc, panel):
    for bad in (
        {"evidence": [{"kind": "panel", "panel": "p99"}]},
        {"evidence": [{"kind": "annotation", "annotation": "a99"}]},
        {"hypothesis": "h99", "stance": "for"},
    ):
        data = finding_in(svc).model_dump() | bad
        with pytest.raises(NotFound):
            svc.ws.finding_create(FindingIn(**data), "claude")


def test_finding_linked_to_hypothesis_against(svc, panel):
    h = svc.ws.hypothesis_create("cache cold", "claude")
    f = svc.ws.finding_create(finding_in(svc, hypothesis=h.id, stance="against"), "claude")
    assert svc.ws.objects.get_hypothesis(h.id).evidence_against == [f.id]
    assert svc.ws.objects.get_hypothesis(h.id).evidence_for == []


def test_finding_verdict_by_user_is_intentional(svc, panel):
    f = svc.ws.finding_create(finding_in(svc), "claude")
    out = svc.ws.finding_verdict(f.id, "rejected", "user", comment="wrong window")
    assert out.verdict == "rejected"
    e = events(svc)[-1]
    assert e.klass == "intentional" and e.type == "finding.verdict" and e.object_id == f.id
    assert e.payload == {"verdict": "rejected", "comment": "wrong window", "claim": "p99 doubled"}


def test_hypothesis_update_records_transition_and_stays_visible(svc):
    h = svc.ws.hypothesis_create("cache cold", "claude")
    assert events(svc)[-1].type == "hypothesis.created"
    assert events(svc)[-1].payload == {"statement": "cache cold"}
    svc.ws.hypothesis_update(h.id, "refuted", "user", note="nope")
    e = events(svc)[-1]
    assert e.type == "hypothesis.status_changed" and e.klass == "intentional"
    assert e.payload == {"from": "proposed", "to": "refuted", "note": "nope"}
    hyps = svc.ws.snapshot()["hypotheses"]
    assert [(x["id"], x["status"]) for x in hyps] == [(h.id, "refuted")]
    with pytest.raises(NotFound):
        svc.ws.hypothesis_update("h99", "refuted", "user")


def test_hypothesis_hide_and_unhide_logs_event_and_leaves_status(svc):
    h = svc.ws.hypothesis_create("cache cold", "claude")
    hidden = svc.ws.hypothesis_hide(h.id, True, "user", reason="duplicate of h4")
    assert (hidden.hidden, hidden.hidden_reason, hidden.status) == (
        True,
        "duplicate of h4",
        "proposed",
    )
    e = events(svc)[-1]
    assert (e.type, e.object_id, e.klass, e.actor) == (
        "hypothesis.hidden",
        h.id,
        "intentional",
        "user",
    )
    assert e.payload == {"hidden": True, "reason": "duplicate of h4"}

    shown = svc.ws.hypothesis_hide(h.id, False, "user")
    assert (shown.hidden, shown.hidden_reason) == (False, None)
    assert events(svc)[-1].payload == {"hidden": False}


def test_unhide_never_stores_or_logs_a_reason(svc):
    # a reason only ever describes why something is hidden; passing one while unhiding must
    # not be persisted (set_hypothesis_hidden clears it) or shown in the event, which would
    # otherwise misleadingly describe a reason that was never actually recorded
    h = svc.ws.hypothesis_hide(svc.ws.hypothesis_create("cache cold", "claude").id, True, "user")
    unhidden = svc.ws.hypothesis_hide(h.id, False, "user", reason="ignored")
    assert unhidden.hidden_reason is None
    assert events(svc)[-1].payload == {"hidden": False}

    with pytest.raises(NotFound):
        svc.ws.hypothesis_hide("h99", True, "user")
    with pytest.raises(ValueError, match="reason"):
        svc.ws.hypothesis_hide(h.id, True, "user", reason="  ")


def test_hidden_hypothesis_excluded_from_brief_but_counted(svc):
    h1 = svc.ws.hypothesis_create("cache cold", "claude")
    svc.ws.hypothesis_create("GC pause", "claude")
    svc.ws.hypothesis_hide(h1.id, True, "user", reason="duplicate")
    b = svc.ws.brief()
    assert [x["id"] for x in b["hypotheses"]] == ["h2"]
    assert b["hypotheses_hidden"] == 1
    # still fully listed (citable) in the snapshot the UI reads, with its own filter toggle
    snap_ids = [x["id"] for x in svc.ws.snapshot()["hypotheses"]]
    assert snap_ids == ["h1", "h2"]


def test_hidden_but_cited_hypothesis_stays_in_brief(svc, panel):
    h = svc.ws.hypothesis_create("cache cold", "claude")
    svc.ws.finding_create(finding_in(svc, hypothesis=h.id, stance="against"), "claude")
    svc.ws.hypothesis_hide(h.id, True, "user", reason="duplicate of h4")
    b = svc.ws.brief()
    # hiding must never break a citation (fygk): a cited hypothesis stays in the active list,
    # just flagged, and the hidden count only covers the uncited rest
    assert [x["id"] for x in b["hypotheses"]] == [h.id]
    assert b["hypotheses"][0]["hidden"] is True
    assert "hypotheses_hidden" not in b


def test_gap_create(svc):
    g = svc.ws.gap_create(
        GapIn(
            missing_signal="queue depth",
            needed_for="saturation",
            suggestion={"name": "queue_depth", "type": "gauge"},
        ),
        "claude",
    )
    e = events(svc)[-1]
    assert (e.type, e.object_id, e.klass) == ("gap.created", g.id, "internal")
    assert e.payload == {"missing_signal": "queue depth", "needed_for": "saturation"}


def test_ask_and_post_message(svc, panel):
    sel = TimeSpan(start_ms=0, end_ms=300_000)
    t = svc.ws.ask("why the dip?", "user", anchor=panel.id, selection=sel)
    assert t.id.startswith("t") and [m.text for m in t.messages] == ["why the dip?"]
    e = events(svc)[-1]
    assert e.type == "thread.message" and e.klass == "intentional" and e.object_id == t.id
    assert e.payload["anchor"] == panel.id
    assert e.payload["selection"] == {"start_ms": 0, "end_ms": 300_000}
    assert e.payload["text"] == "why the dip?" and e.payload["thread"] == t.id

    m = svc.ws.post_message(t.id, "checking", "claude")
    e2 = events(svc)[-1]
    assert e2.klass == "internal" and e2.actor == "claude" and e2.payload["message"] == m.id
    assert e2.payload["anchor"] == panel.id
    assert [x.text for x in svc.ws.objects.get_thread(t.id).messages] == [
        "why the dip?",
        "checking",
    ]
    with pytest.raises(NotFound):
        svc.ws.post_message("t99", "x", "claude")
    with pytest.raises(NotFound):
        svc.ws.ask("x", "user", anchor="p99")


def test_close_panel_and_focus(svc, panel):
    svc.ws.close_panel(panel.id, "user")
    e = events(svc)[-1]
    assert (e.type, e.object_id, e.klass, e.payload) == ("panel.closed", panel.id, "ambient", {})
    assert svc.ws.list_panels() == []
    assert svc.ws.set_focus(TimeSpan(start_ms=1, end_ms=2), "user") is None
    e = events(svc)[-1]
    assert (e.type, e.object_id, e.payload) == ("focus.changed", None, {"start_ms": 1, "end_ms": 2})


def _group_of(svc, *panels):
    return svc.ws.group_create(
        "claude",
        kind="metric_set",
        key="k",
        source="s",
        start_ms=1,
        end_ms=2,
        step_ms=1,
        basis="supplied",
        roles=[GroupRole(role=f"r{i}", panel=p.id, view="lines") for i, p in enumerate(panels)],
    )


def test_reopen_panel_round_trips_and_logs_the_actor(svc, panel):
    svc.ws.close_panel(panel.id, "user")
    p = svc.ws.reopen_panel(panel.id, "claude")
    e = events(svc)[-1]
    assert (e.type, e.object_id, e.klass, e.actor) == (
        "panel.reopened",
        panel.id,
        "internal",
        "claude",
    )
    assert not p.closed and p.dataset_ids == panel.dataset_ids and p.question == panel.question
    assert [x.id for x in svc.ws.list_panels()] == [panel.id]


def test_reopen_an_open_panel_is_a_noop_and_logs_nothing(svc, panel):
    before = svc.log.last_seq
    assert not svc.ws.reopen_panel(panel.id, "user").closed
    assert svc.log.last_seq == before


def test_reopen_unknown_ids_raise(svc, panel):
    with pytest.raises(NotFound):
        svc.ws.reopen_panel("p99", "user")
    with pytest.raises(NotFound):
        svc.ws.reopen_group("pg99", "user")


def test_reopen_group_reopens_its_panels_and_lists_in_the_snapshot(svc, panel):
    p2 = svc.show("d1", "second?").panel
    g = _group_of(svc, panel, p2)
    svc.ws.close_group(g.id, "user")
    snap = svc.ws.snapshot()
    assert snap["panels"] == [] and snap["groups"] == []
    assert [x["id"] for x in snap["closed_groups"]] == [g.id]
    assert snap["closed_groups"][0]["panels"] == [panel.id, p2.id]
    out = svc.ws.reopen_group(g.id, "claude")
    assert not out.closed
    assert {p.id for p in svc.ws.list_panels()} == {panel.id, p2.id}
    kinds = [(e.type, e.actor) for e in events(svc)[-3:]]
    assert ("panel_group.reopened", "claude") in kinds
    snap = svc.ws.snapshot()
    assert [x["id"] for x in snap["groups"]] == [g.id] and snap["closed_groups"] == []
    again = svc.log.last_seq
    svc.ws.reopen_group(g.id, "claude")  # already open: no-op
    assert svc.log.last_seq == again


def test_snapshot_keys_and_exclusions(svc, panel):
    a = svc.ws.annotate(AnnotationIn(kind="note", panel=panel.id, label="hi"), "user")
    svc.ws.delete_annotation(a.id, "user")
    p2 = svc.show("d1", "second?").panel
    svc.ws.close_panel(p2.id, "user")
    snap = svc.ws.snapshot()
    assert set(snap) == {
        "panels",
        "annotations",
        "hypotheses",
        "findings",
        "gaps",
        "groups",
        "closed_panels",
        "closed_groups",
        "code",
        "threads",
        "last_seq",
    }
    assert [p["id"] for p in snap["panels"]] == [panel.id]
    assert [p["id"] for p in snap["closed_panels"]] == [p2.id]
    assert snap["annotations"] == []
    assert snap["last_seq"] == svc.log.last_seq
    json.dumps(snap)


def test_snapshot_messages_carry_their_event_seq(svc):
    t = svc.ws.ask("why?", "user")
    svc.ws.post_message(t.id, "because", "claude")
    msgs = svc.ws.snapshot()["threads"][0]["messages"]
    by_seq = {e.seq: e.payload["message"] for e in events(svc) if e.type == "thread.message"}
    assert [m["seq"] for m in msgs] == sorted(by_seq)
    assert [m["id"] for m in msgs] == [by_seq[s] for s in sorted(by_seq)]


def test_brief_under_budget_truncates_and_keeps_open_threads(svc, panel):
    for i in range(50):
        svc.ws.finding_create(
            finding_in(svc).model_copy(update={"claim": f"claim {i} " + "x" * 80}), "claude"
        )
        svc.ws.ask(f"question {i} " + "y" * 150, "user")
    t = svc.ws.ask("answered one", "user")
    svc.ws.post_message(t.id, "done", "claude")
    b = svc.ws.brief()
    assert len(json.dumps(b)) <= 4096
    assert b["more_findings"] > 0 or b["more_open_threads"] > 0
    assert b["last_seq"] == svc.log.last_seq
    assert all(x["id"] != t.id for x in b["open_threads"])
    assert b["open_threads"] and b["open_threads"][0]["last"].startswith("question")


def test_brief_small_workspace_has_no_more_keys(svc, panel):
    svc.ws.ask("hello there", "user", anchor=panel.id)
    b = svc.ws.brief()
    assert not [k for k in b if k.startswith("more_")]
    assert b["open_threads"][0]["last"] == "hello there"
    assert b["panels"][0]["id"] == panel.id


def test_activity_since(svc, panel):
    start = svc.log.last_seq
    svc.ws.hypothesis_create("h", "claude")
    svc.ws.ask("hey", "user")
    out = svc.ws.activity(since=start)
    assert out["last_seq"] == svc.log.last_seq
    assert [e["type"] for e in out["events"]] == ["hypothesis.created", "thread.message"]
    for row, e in zip(out["events"], events(svc, start), strict=True):
        assert set(row) == {"seq", "actor", "type", "object_id", "summary"}
        assert row["summary"] == describe_event(e)
    assert len(svc.ws.activity(limit=1)["events"]) == 1


def _rows(svc):
    return svc.ws.workspace.connection.execute("SELECT COUNT(*) FROM objects").fetchone()[0]


def test_failure_after_first_write_rolls_back_everything(svc, panel, monkeypatch):
    f = svc.ws.finding_create(finding_in(svc), "claude")
    objects_before, seq_before = _rows(svc), svc.log.last_seq
    q = svc.log.subscribe()

    def boom(*a, **k):
        raise RuntimeError("boom")

    monkeypatch.setattr(svc.ws.workspace, "set_answered", boom)
    with pytest.raises(RuntimeError):
        svc.ws.finding_create(finding_in(svc, answers_panel=panel.id), "claude")
    assert _rows(svc) == objects_before
    assert svc.log.last_seq == seq_before
    assert q.empty()
    assert svc.ws.workspace.get_panel(panel.id).status == "open"

    monkeypatch.undo()
    monkeypatch.setattr(svc.ws.objects, "link_evidence", boom)
    h = svc.ws.hypothesis_create("h", "claude")
    q.get_nowait()
    seq, rows = svc.log.last_seq, _rows(svc)
    with pytest.raises(RuntimeError):
        svc.ws.finding_create(finding_in(svc, hypothesis=h.id, stance="for"), "claude")
    assert (svc.log.last_seq, _rows(svc)) == (seq, rows)
    assert f.id  # earlier finding untouched
    assert q.empty()


def test_subscriber_gets_events_only_after_commit(svc, panel):
    q = svc.log.subscribe()
    with svc.log.transaction():
        svc.log.append("claude", "x.y", None, {})
        assert q.empty()
    assert q.get_nowait()["type"] == "x.y"
    with pytest.raises(ValueError), svc.log.transaction():
        svc.log.append("claude", "x.z", None, {})
        raise ValueError
    assert q.empty()
    svc.ws.hypothesis_create("h", "claude")
    assert q.get_nowait()["type"] == "hypothesis.created"


def test_claim_still_works_after_transactions(svc, panel):
    svc.ws.ask("hi", "user")
    intentional, _ = svc.log.claim("c")
    assert [e.type for e in intentional] == ["thread.message"]


def test_bad_actor_writes_nothing(svc, panel):
    seq, rows = svc.log.last_seq, _rows(svc)
    with pytest.raises(ValueError, match="actor"):
        svc.ws.hypothesis_create("h", "mallory")  # type: ignore[arg-type]
    with pytest.raises(ValueError, match="actor"):
        svc.ws.ask("hi", actor="mallory")  # type: ignore[arg-type]
    assert (svc.log.last_seq, _rows(svc)) == (seq, rows)


def test_ask_anchor_validation(svc, panel):
    a = svc.ws.annotate(AnnotationIn(kind="note", panel=panel.id, label="n"), "user")
    h = svc.ws.hypothesis_create("h", "claude")
    f = svc.ws.finding_create(finding_in(svc), "claude")
    g = svc.ws.gap_create(
        GapIn(missing_signal="s", needed_for="n", suggestion={"name": "m", "type": "gauge"}),
        "claude",
    )
    for anchor in (a.id, h.id, f.id, g.id, panel.id):
        assert svc.ws.ask("q", "user", anchor=anchor).anchor == anchor
    seq = svc.log.last_seq
    for bad in ("nonsense", "x1", "", "t1", "p"):
        with pytest.raises(ValueError):
            svc.ws.ask("q", "user", anchor=bad)
    for missing in ("a99", "h99", "f99", "g99", "p99"):
        with pytest.raises(NotFound):
            svc.ws.ask("q", "user", anchor=missing)
    assert svc.log.last_seq == seq


def test_activity_cursor_and_truncation(svc, panel):
    start = svc.log.last_seq
    for i in range(5):
        svc.ws.hypothesis_create(f"h{i}", "claude")
    out = svc.ws.activity(since=start, limit=2)
    assert len(out["events"]) == 2 and out["truncated"] is True
    assert out["next_since"] == out["events"][-1]["seq"] == start + 2
    out2 = svc.ws.activity(since=out["next_since"], limit=50)
    assert [e["seq"] for e in out2["events"]] == [start + 3, start + 4, start + 5]
    assert out2["truncated"] is False and out2["next_since"] == out2["last_seq"]
    empty = svc.ws.activity(since=out2["last_seq"])
    assert empty["events"] == [] and empty["next_since"] == out2["last_seq"]
    assert empty["truncated"] is False


def test_highlight_rejects_unknown_objects(svc):
    with pytest.raises(NotFound):
        svc.ws.highlight("p99", "claude")
    with pytest.raises(ValueError):
        svc.ws.highlight("zz", "claude")


def test_highlight_and_unhighlight_events(svc):
    h = svc.ws.hypothesis_create("saturation", "claude")
    e = svc.ws.highlight(h.id, "claude", note="look", ttl_ms=1000)
    assert (e.type, e.object_id, e.klass) == ("object.highlighted", h.id, "internal")
    assert e.payload == {"note": "look", "ttl_ms": 1000}
    u = svc.ws.highlight(h.id, "user", note="why?", ttl_ms=None)
    assert u.klass == "intentional" and u.payload["ttl_ms"] is None
    c = svc.ws.unhighlight(h.id, "user")
    assert (c.type, c.object_id, c.klass) == ("object.unhighlighted", h.id, "internal")


async def _panel(svc):
    ds = (await svc.query("up", start="now-2h", end="now-1h"))["dataset"]
    return svc.show(ds, "Is it up?").panel.id


async def test_claude_suggests_and_user_selects_a_view(svc):
    pid = await _panel(svc)
    v, warnings = svc.ws.suggest_y_view(
        pid,
        YView(
            mode="band",
            label="steady band",
            reason="ignore the spike",
            lo=0.4,
            hi=1.0,
            author="claude",
        ),
        "claude",
    )
    assert v.id == "v1" and warnings == ["band extends below the data (min 0.5)"]
    p = svc.ws.select_y_view(pid, "user", suggestion="v1")
    assert p.spec["y"]["selected"]["label"] == "steady band"
    ev = svc.log.since(0)[-1]
    assert (ev.type, ev.klass) == ("panel.y_view_selected", "ambient")
    assert 'switched p1 y-view to "steady band"' in describe_event(ev)
    assert svc.ws.brief()["panels"][0]["y_view"] == "steady band"


async def test_builtin_selection_and_auto_clears(svc):
    pid = await _panel(svc)
    assert (
        svc.ws.select_y_view(pid, "user", mode="log").spec["y"]["selected"]["label"] == "log scale"
    )
    assert svc.ws.select_y_view(pid, "user", mode="auto").spec["y"]["selected"] is None


async def test_suggestion_limits_and_replace(svc):
    pid = await _panel(svc)
    for i in range(4):
        svc.ws.suggest_y_view(
            pid, YView(mode="data", label=f"v{i}", reason="r", author="claude"), "claude"
        )
    with pytest.raises(ValueError, match="replace"):
        svc.ws.suggest_y_view(
            pid, YView(mode="zero", label="z", reason="r", author="claude"), "claude"
        )
    v, _ = svc.ws.suggest_y_view(
        pid, YView(mode="zero", label="z", reason="r", author="claude"), "claude", replace=True
    )
    assert [x["id"] for x in svc.workspace.get_panel(pid).spec["y"]["views"]] == [v.id] == ["v5"]


async def test_refusals(svc):
    pid = await _panel(svc)
    with pytest.raises(ValueError, match="percentile"):
        svc.ws.select_y_view(pid, "user", mode="meaningful")
    with pytest.raises(NotFound):
        svc.ws.select_y_view(pid, "user", suggestion="v9")
    assert svc.log.since(0)[-1].type == "panel.created"  # nothing logged on refusal


async def test_indexed_selection_window_and_week(svc):
    pid = await _panel(svc)
    p = svc.ws.select_y_view(pid, "user", mode="indexed", baseline="window")
    assert p.spec["y"]["selected"] == {
        **p.spec["y"]["selected"],
        "mode": "indexed",
        "baseline": "window",
        "label": "÷ own mean",
    }
    data = svc.panel_data(pid, 800)["index"]
    assert data["baseline"] == "window" and data["label"].startswith("1 = each series' mean over")
    ref = await svc.ensure_reference(pid, "previous", "user")
    svc.ws.select_y_view(pid, "user", mode="indexed", baseline="previous", reference=ref)
    ix = svc.panel_data(pid, 800)["index"]
    assert (
        ix["series"][0]["ts"] == svc.panel_data(pid, 800)["series"][0]["ts"]
    )  # same grid after shift + LOD


class AllHoleSource(FakeSource):
    """Every series loses the same three 1m buckets 2-5 min past each hour."""

    async def fetch(self, expr, rng, step_ms):
        res = await super().fetch(expr, rng, step_ms)
        kept = [
            r for r in res.buckets.to_pylist() if not 120_000 <= r["ts_ms"] % 3_600_000 < 300_000
        ]
        return FetchResult(pa.Table.from_pylist(kept, schema=BUCKET_SCHEMA), res.series)


def claim_in(dataset, start_ms, end_ms):
    ev = [{"kind": "statistic", "dataset": dataset, "name": "n", "value": 1.0,
           "exact": True, "method": "count"}]  # fmt: skip
    sc = {**scope(), "time_range": {"start_ms": start_ms, "end_ms": end_ms}}
    return FindingIn(claim="avg dropped", scope=sc, evidence=ev)


async def _queried(tmp_path, source):
    svc = make_service(tmp_path, source)
    ds = (await svc.query("up", start="now-2h", end="now-1h", step="1m"))["dataset"]
    meta = svc.datasets.meta(ds)
    first = next(t for t in range(meta.start_ms, meta.end_ms + 1, 60_000)
                 if 120_000 <= t % 3_600_000 < 300_000)  # fmt: skip
    return svc, ds, meta, first


async def test_finding_over_a_window_with_no_data_is_rejected(tmp_path):
    svc, ds, _, hole = await _queried(tmp_path, AllHoleSource())
    with pytest.raises(ValueError, match="coverage"):
        svc.ws.finding_create(claim_in(ds, hole - 60_000, hole + 120_000), "claude")


async def test_finding_over_a_partial_window_is_created_with_a_warning(tmp_path):
    svc, ds, _, hole = await _queried(tmp_path, HoleySource())
    f = svc.ws.finding_create(claim_in(ds, hole - 60_000, hole + 120_000), "claude")
    assert len(f.caveats) == 1 and f.caveats[0].startswith(f"{ds}: 1 of 2 series")
    assert 'no samples: {instance="i0"}' in f.caveats[0]  # the silent one, by name


def claim_on(dataset, start_ms, end_ms, selector):
    data = claim_in(dataset, start_ms, end_ms).model_dump()
    data["scope"]["selector"] = selector
    return FindingIn(**data)


async def test_claim_coverage_follows_the_selector(tmp_path):
    svc, ds, _, hole = await _queried(tmp_path, HoleySource())
    a, b = hole - 60_000, hole + 120_000
    with pytest.raises(ValueError, match=r'instance="i0"\} has no samples'):
        svc.ws.finding_create(claim_on(ds, a, b, 'up{instance="i0"}'), "claude")
    assert svc.ws.finding_create(claim_on(ds, a, b, 'up{instance="i1"}'), "claude").caveats == []
    with pytest.raises(ValueError, match="does not contain"):
        svc.ws.finding_create(claim_on(ds, a, b, 'up{instance="i9"}'), "claude")
    with pytest.raises(ValueError, match="does not contain.*metric 'up'"):
        svc.ws.finding_create(claim_on(ds, a, b, 'down{instance="i1"}'), "claude")


async def test_evidence_of_another_metric_is_skipped_not_blocking(tmp_path):
    svc, up, _, hole = await _queried(tmp_path, HoleySource())
    errs = (await svc.query("errors_total", start="now-2h", end="now-1h", step="1m"))["dataset"]
    data = claim_on(up, hole - 60_000, hole + 120_000, 'up{instance="i1"}').model_dump()
    data["evidence"] = [*data["evidence"], {**data["evidence"][0], "dataset": errs}]
    f = svc.ws.finding_create(FindingIn(**data), "claude")
    [note] = f.caveats
    assert note.startswith(f"{errs}: The claim names series") and "Not checked" in note
    data["scope"]["selector"] = 'other{instance="i1"}'  # no evidence dataset matches: block
    with pytest.raises(ValueError, match="does not contain"):
        svc.ws.finding_create(FindingIn(**data), "claude")


async def test_finding_over_a_clean_window_gains_no_caveats(tmp_path):
    svc, ds, meta, _ = await _queried(tmp_path, HoleySource())
    f = svc.ws.finding_create(claim_in(ds, meta.start_ms, meta.start_ms + 600_000), "claude")
    assert f.caveats == []


async def test_panel_evidence_goes_through_the_coverage_check(tmp_path):
    svc, ds, _, hole = await _queried(tmp_path, AllHoleSource())
    pid = svc.show(ds, "Holes?").panel.id
    data = claim_in(ds, hole - 60_000, hole + 120_000).model_dump()
    data["evidence"] = [{"kind": "panel", "panel": pid}]
    with pytest.raises(ValueError, match="coverage"):
        svc.ws.finding_create(FindingIn(**data), "claude")


async def test_distribution_evidence_is_skipped(tmp_path):
    svc = make_service(tmp_path)
    ds = (await svc.query_distribution("lat_bucket", start="now-2h", end="now-1h"))["dataset"]
    assert svc.datasets.meta(ds).representation == "distribution"
    f = svc.ws.finding_create(claim_in(ds, 0, 60_000), "claude")
    assert f.caveats == []


class CoarseScrapeSource(FakeSource):
    """Configured at 15s but really scraped once a minute: one sample per 1m bucket."""

    async def fetch(self, expr, rng, step_ms):
        res = await super().fetch(expr, rng, step_ms)
        b = res.buckets.to_pylist()
        for r in b:
            r["count"] = 1
        return FetchResult(pa.Table.from_pylist(b, schema=BUCKET_SCHEMA), res.series)


async def test_coarse_scrape_series_is_fully_covered_and_findings_are_accepted(tmp_path):
    svc, ds, meta, _ = await _queried(tmp_path, CoarseScrapeSource())
    summary = svc._time_summary(meta, svc.datasets.get(ds)[1], svc.clock())
    assert "missing_data" not in summary["caveats"]
    f = svc.ws.finding_create(claim_in(ds, meta.start_ms, meta.start_ms + 600_000), "claude")
    assert f.caveats == []


async def test_claim_whose_labels_no_evidence_checks_is_blocked(tmp_path):
    svc, up, _, hole = await _queried(tmp_path, HoleySource())
    total = await svc.query("sum(errors_total)", start="now-2h", end="now-1h", step="1m")
    errs = total["dataset"]
    a, b = hole - 60_000, hole + 120_000
    data = claim_on(up, a, b, 'up{instance="x"}').model_dump()
    data["evidence"] = [*data["evidence"], {**data["evidence"][0], "dataset": errs}]
    with pytest.raises(ValueError, match="does not contain"):  # up has no instance="x"
        svc.ws.finding_create(FindingIn(**data), "claude")
    data["evidence"] = [{**data["evidence"][0], "dataset": errs}]
    data["scope"]["selector"] = 'errors_total{pod="x"}'
    with pytest.raises(ValueError, match="nothing checked the claimed series"):
        svc.ws.finding_create(FindingIn(**data), "claude")


async def test_unchecked_metric_name_is_noted_once_per_finding(tmp_path):
    svc, _, _, _ = await _queried(tmp_path, HoleySource())
    meta_start = svc.datasets.meta("d1").start_ms
    q = [(await svc.query(e, start="now-2h", end="now-1h", step="1m"))["dataset"]
         for e in ("sum by (instance) (up)", "max by (instance) (up)")]  # fmt: skip
    data = claim_on(q[0], meta_start, meta_start + 600_000, 'up{instance="i1"}').model_dump()
    data["evidence"] = [{**data["evidence"][0], "dataset": d} for d in q]
    f = svc.ws.finding_create(FindingIn(**data), "claude")
    notes = [c for c in f.caveats if "not checked" in c]
    assert len(notes) == 1 and notes[0].startswith(f"{q[0]}, {q[1]}: ")


@pytest.mark.parametrize(
    "plot",
    [
        lambda svc: svc.plot_csv("typed?", f"ts,a\n{NOW - 60_000},1\n{NOW},2\n"),
        lambda svc: svc.plot_table("typed?", {"ts": [NOW - 60_000, NOW], "a": [1, 2]}),
    ],
    ids=["plot_csv", "plot_table"],
)
def test_finding_cannot_cite_data_the_caller_typed_in(svc, plot):
    panel = plot(svc).panel
    dataset = panel.dataset_ids[0]
    stat = [e.model_dump() for e in finding_in(svc, dataset=dataset).evidence]
    for evidence in ([{"kind": "panel", "panel": panel.id}], stat):
        data = finding_in(svc).model_dump() | {"evidence": evidence}
        with pytest.raises(ValueError, match="supplied by the caller"):
            svc.ws.finding_create(FindingIn(**data), "claude")
