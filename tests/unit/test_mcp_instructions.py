from telemetry_nerd.mcp.server import INSTRUCTIONS


def test_instructions_name_the_rules_and_tools_claude_needs():
    text = " ".join(INSTRUCTIONS.split())
    # contradictions go through findings
    assert 'stance="against"' in text and "hypothesis_update" in text
    # distributions for latency, percentile bands and ccdf
    assert "query_distribution" in text and 'mark="histogram"' in text
    assert 'mark="percentiles"' in text and "ccdf" in text
    # tier-1 first, inputs up front for run_code; the tier2 skill and code_get
    assert "run_code" in text and "tier-1 tools first" in text
    assert "inputs" in text and "uncertainty" in text
    assert "tier2-code" in text and "code_get" in text
    # bvx: after qxp the daemon refuses claims beyond evidence and unsupported 'supported'
    for word in ("scope_note", "alternatives_considered", "source_flags", "beyond_evidence",
                 "claim_beyond_evidence", "concrete subject"):  # fmt: skip
        assert word in text, word
    # a new question is a new workspace
    assert "workspace_create(title, question)" in text and "workspace_switch" in text
    assert "never changes the workspace except these" in text


async def test_analyze_docstring_names_the_absent_as_zero_caveat(tmp_path):
    from mcp import Client

    from telemetry_nerd.mcp.server import build_mcp
    from tests.unit.fakes import make_service

    async with Client(build_mcp(make_service(tmp_path), "http://x")) as c:
        tools = {t.name: t for t in (await c.list_tools()).tools}
    assert "absent_as_zero" in (tools["analyze"].description or "")
