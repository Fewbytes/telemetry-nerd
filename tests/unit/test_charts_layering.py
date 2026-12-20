import ast
from pathlib import Path

import telemetry_nerd.charts as charts_pkg


def test_charts_package_does_not_import_catalog():
    offenders = []
    for path in Path(charts_pkg.__file__).parent.glob("*.py"):
        for node in ast.walk(ast.parse(path.read_text())):
            names = (
                [a.name for a in node.names]
                if isinstance(node, ast.Import)
                else [node.module or ""]
                if isinstance(node, ast.ImportFrom)
                else []
            )
            offenders += [
                f"{path.name}: {n}" for n in names if n.startswith("telemetry_nerd.catalog")
            ]
    assert not offenders, (
        f"charts/ is the UI layer and must not import catalog/ ({offenders}); "
        "put stateless name rules in charts/name_facts.py instead"
    )
