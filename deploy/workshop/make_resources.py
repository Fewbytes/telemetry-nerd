# /// script
# requires-python = ">=3.12"
# ///
"""Write nginx/html/index.html: the workshop resources page (copy-paste source URLs).

    uv run deploy/workshop/make_resources.py [--public-url https://tn-workshop.fewbytes.com]

Public sources come from src/telemetry_nerd/sources/public-sources.toml, so the page lists
exactly what `source_connect(name=...)` knows.
"""

from __future__ import annotations

import argparse
import html
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parent
REGISTRY = HERE.parents[1] / "src/telemetry_nerd/sources/public-sources.toml"
REPO = "https://github.com/Fewbytes/telemetry-nerd"

CSS = """
:root { --fg:#1b2124; --muted:#5b6670; --line:#e3e6e8; --bg:#fff; --chip:#f4f6f7; --accent:#23453b; }
* { box-sizing: border-box; }
body { margin: 0; font: 16px/1.5 -apple-system, "Avenir Next", "Helvetica Neue", Helvetica, Arial, sans-serif;
       color: var(--fg); background: var(--bg); }
main { max-width: 1040px; margin: 0 auto; padding: 32px 24px 64px; }
header { display: flex; gap: 20px; align-items: center; margin-bottom: 8px; }
header img { width: 72px; height: 72px; }
h1 { font-size: 28px; margin: 0; }
h2 { font-size: 20px; margin: 40px 0 8px; padding-bottom: 6px; border-bottom: 1px solid var(--line); }
p, .muted { color: var(--muted); }
table { width: 100%; border-collapse: collapse; font-size: 15px; }
th, td { text-align: left; vertical-align: top; padding: 10px 8px; border-bottom: 1px solid var(--line); }
th { font-weight: 600; color: var(--muted); font-size: 13px; text-transform: uppercase; letter-spacing: .03em; }
td.name { font-weight: 600; white-space: nowrap; }
.copy { display: flex; gap: 6px; align-items: flex-start; }
code { font: 13px/1.45 ui-monospace, SFMono-Regular, Menlo, monospace; background: var(--chip);
       padding: 3px 6px; border-radius: 4px; word-break: break-all; }
pre { margin: 0; flex: 1; }
pre code { display: block; padding: 8px 10px; white-space: pre-wrap; }
button { font: 12px/1 inherit; border: 1px solid var(--line); background: #fff; border-radius: 4px;
         padding: 6px 8px; cursor: pointer; color: var(--fg); white-space: nowrap; }
button:hover { border-color: var(--accent); }
button.done { background: var(--accent); color: #fff; border-color: var(--accent); }
.note { font-size: 14px; }
a { color: var(--accent); }
"""

JS = """
document.querySelectorAll('button[data-copy]').forEach(b => b.addEventListener('click', async () => {
  const t = document.getElementById(b.dataset.copy).innerText;
  try { await navigator.clipboard.writeText(t); } catch (e) {
    const r = document.createRange(); r.selectNodeContents(document.getElementById(b.dataset.copy));
    const s = getSelection(); s.removeAllRanges(); s.addRange(r); document.execCommand('copy'); s.removeAllRanges();
  }
  b.textContent = 'copied'; b.classList.add('done');
  setTimeout(() => { b.textContent = 'copy'; b.classList.remove('done'); }, 1200);
}));
"""

_n = 0


def copy(text: str, block: bool = False) -> str:
    """A copyable value with a copy button."""
    global _n
    _n += 1
    cid = f"c{_n}"
    body = f'<code id="{cid}">{html.escape(text)}</code>'
    if block:
        body = f"<pre>{body}</pre>"
    return f'<div class="copy">{body}<button data-copy="{cid}">copy</button></div>'


def row(*cells: str, name: bool = True) -> str:
    tds = "".join(
        f'<td class="name">{c}</td>' if i == 0 and name else f"<td>{c}</td>"
        for i, c in enumerate(cells)
    )
    return f"<tr>{tds}</tr>"


def page(public: str) -> str:
    g, k, vm, es = f"{public}/grafana", f"{public}/kibana/", f"{public}/vm", f"{public}/es"
    sources = tomllib.loads(REGISTRY.read_text())["source"]

    nerdshop = "\n".join(
        [
            row(
                "Grafana", f'<a href="{g}/">{g}/</a>', "Conventional dashboards (wrong on purpose)"
            ),
            row("Kibana", f'<a href="{k}">{k}</a>', "Access logs, Lens panels"),
            row(
                "Metrics via Grafana",
                copy(
                    f'Connect Grafana {g} datasource uid nerdshop-vm as source "nerdshop" and learn it.',
                    True,
                ),
                "Recommended. Same path you'd use at work: Grafana's datasource proxy.",
            ),
            row(
                "Logs via Grafana",
                copy(
                    f'Connect Grafana {g} datasource uid nerdshop-es as source "nerdshop-logs".',
                    True,
                ),
                "Index and time field are read from the datasource.",
            ),
            row(
                "Prometheus API",
                copy(vm),
                "Direct, read-only (VictoriaMetrics). Paste as the source URL.",
            ),
            row(
                "Elasticsearch",
                copy(es),
                "Direct, read-only. Index <code>nerdshop-access-*</code>, time field <code>@timestamp</code>.",
            ),
        ]
    )

    public_rows = "\n".join(
        row(
            html.escape(s["name"]),
            copy(f'source_connect(name="{s["name"]}")')
            + f'<div class="note muted">{html.escape(s["url"])}</div>',
            f"<b>{html.escape(s.get('backend', ''))}</b> · {html.escape(s.get('suggested_use', ''))}",
        )
        for s in sources
    )

    install = "\n".join(
        [
            row(
                "Plugin 1/2",
                copy("/plugin marketplace add Fewbytes/telemetry-nerd"),
                "In Claude Code.",
            ),
            row(
                "Plugin 2/2",
                copy("/plugin install telemetry-nerd@telemetry-nerd"),
                "Paste separately, then quit Claude Code.",
            ),
            row(
                "Start Claude",
                copy("claude --dangerously-load-development-channels server:telemetry-nerd"),
                "Start Claude Code this way: clicks in the workspace reach Claude live.",
            ),
            row(
                "Check",
                copy("Is Telemetry Nerd running? Give me the workspace URL.", True),
                "Then open http://127.0.0.1:7070",
            ),
            row(
                "Container",
                copy(
                    "docker run -d -p 127.0.0.1:7070:7070 -v tn-data:/data ghcr.io/fewbytes/telemetry-nerd:latest",
                    True,
                ),
                "No Python? Run the daemon in a container.",
            ),
            row(
                "Prerequisites",
                f'<a href="{REPO}/blob/workshop/devopsdays-2026/docs/intro-presentation/PREREQS.md">PREREQS.md</a>',
                "",
            ),
            row(
                "Lab 1 CSV",
                f'<a href="{REPO}/raw/master/docs/intro-presentation/data/release-latency.csv">release-latency.csv</a>',
                "Latency samples for two releases.",
            ),
        ]
    )

    return f"""<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Telemetry Nerd workshop · resources</title>
<link rel="icon" href="icon.svg">
<style>{CSS}</style></head>
<body><main>
<header><img src="icon.svg" alt=""><div>
<h1>Telemetry Nerd workshop</h1>
<div class="muted">DevOpsDays Tel Aviv 2026 · copy-paste resources · <a href="{REPO}">{REPO.removeprefix("https://")}</a></div>
</div></header>

<h2>Install</h2>
<table><tr><th></th><th>Copy</th><th>Notes</th></tr>
{install}
</table>

<h2>Nerd Shop: the workshop data</h2>
<p class="note">A synthetic shop with planted problems. Everything here is read-only and public for the
workshop; it goes away afterwards. Paste a line into Claude Code.</p>
<table><tr><th></th><th>Copy</th><th>Notes</th></tr>
{nerdshop}
</table>

<h2>Public sources</h2>
<p class="note">Real systems, run by others and shared with everyone: Telemetry Nerd queries them slowly
(at most one request per second) and never scans them. Connect by name; Claude can also ask
<code>public_sources</code> for this list.</p>
<table><tr><th>Name</th><th>Connect</th><th>What's there</th></tr>
{public_rows}
</table>
</main>
<script>{JS}</script>
</body></html>
"""


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    ap.add_argument("--public-url", default="https://tn-workshop.fewbytes.com")
    ap.add_argument("--out", type=Path, default=HERE / "nginx/html/index.html")
    a = ap.parse_args()
    a.out.parent.mkdir(parents=True, exist_ok=True)
    a.out.write_text(page(a.public_url.rstrip("/")))
    icon = HERE.parents[1] / "assets/brand/icon.svg"
    (a.out.parent / "icon.svg").write_bytes(icon.read_bytes())
    print(f"wrote {a.out}")


if __name__ == "__main__":
    main()
