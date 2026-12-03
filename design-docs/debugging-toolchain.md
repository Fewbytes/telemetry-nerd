# Debugging toolchain: design note

Card `telemetry-nerd-5iay` (epic, approved by the king 2026-12-02). This note answers the epic's three
open questions with proposals, says what already exists, and splits the work into children. The
answers are proposals until the king confirms them; the children below are not filed.

## 1. What exists

The workspace (`src/telemetry_nerd/workspace/`, one SQLite file per workspace) already holds the
nodes of an investigation:

| Need from the epic | Exists | Gap |
|---|---|---|
| Hypotheses with status | `Hypothesis` (`status`, `status_reason`, `hidden`, `scope`) | no parent/child or "depends on" link; no assumptions as nodes |
| Evidence a claim rests on | `Finding` with typed evidence items; `Hypothesis.evidence_for` / `evidence_against` (lists of ids) | links are two flat lists on the hypothesis, not edges; queries and plots are cited only through findings |
| Rules for sound evidence | `skills/evidence/SKILL.md`, `core/evidence_discipline.py` | none |
| Models | `skills/model-views`, `docs/model-views.md`: RED, USE, Little's law | no skill on *when to pick which* model |
| Agent-side procedure | `skills/triage` | no debugging procedure that drives hypotheses, assumptions and parallel lines |

So the epic is mostly a graph over objects that exist, plus two skills, not a new store.

## 2. Answers to the open questions

**Graph store.** Embedded, in the workspace SQLite file: two tables, `node` (kind, id, status) and
`edge` (from, to, relation), with the existing object ids as node keys. Reasons: the workspace file
is already the unit of persistence and sharing; a separate graph server would break agent-only mode
(`ui-layer-and-compute-server.md` 4.4, `agent-side-skills-and-catalog.md` rule 3); investigation
graphs are small (tens to hundreds of nodes), so recursive CTEs answer every query below without a
graph engine. The compute server stays out of it.

**First-cut models.** Those already implemented: RED, USE, Little's law. A model skill states the
question the model answers, the symptom that selects it, the binding tools it needs, and what a
verdict does and does not license. Advanced models (SPC and others) stay excluded
(`ui-layer-and-compute-server.md` 4.2).

**Where evidence records live.** In the workspace, as they do now (findings reference panels,
annotations and statistics). The repo gets nothing automatic: an agent that wants a reviewable
record exports the graph to a markdown or JSON file on request. A reports bucket is not needed
for the first cut; revisit only if a second consumer appears.

## 3. Graph model

Node kinds: `hypothesis`, `assumption`, `finding`, `evidence` (query, panel, annotation, statistic
reference), `gap`. Status for hypothesis and assumption: the existing `HypothesisStatus` values
plus `assumed` for an assumption not yet checked.

Edges (relation): `supports`, `refutes` (evidence or finding to hypothesis or assumption),
`depends_on` (hypothesis to assumption: if the assumption fails, the hypothesis is `stale`),
`explains` (hypothesis to symptom or another hypothesis it contributes to), `blocked_by` (to gap).

**Parallel lines and multi-causality** need no special structure. A line is a connected set of
nodes under a `symptom` root; any number of hypotheses may `explain` one symptom, and a symptom may
be explained jointly by several confirmed hypotheses (each carries its own contribution note). The
graph is a DAG, not a chain: an assumption may be shared by two lines, and refuting it marks both
`stale`. Mechanical checks (see 4, child 5): no cycles, every `confirmed` hypothesis has at least
one `supports` edge and no unanswered `refutes` edge, every `depends_on` target is not `refuted`.

## 4. Children to file

1. **Graph store and tools**: `node`/`edge` tables, MCP tools `graph_link`, `graph_show` (with
   `stale` propagation and the checks above). Contract change; needs a spec section.
2. **Evidence links as edges**: migrate `evidence_for` / `evidence_against` to `supports` /
   `refutes` edges, and let a finding cite the query or plot id that produced it.
3. **Structured debugging skill** `skills/debugging`: procedure (state symptom, list competing
   hypotheses, write assumptions, pick the cheapest discriminating test, run lines in parallel,
   record outcome, stop rule). Cites only registered tools; test per skill as in
   `agent-side-skills-and-catalog.md` rule 4.
4. **Model-selection skill** `skills/model-selection`: symptom to model table over RED, USE and
   Little's law, with the cases where none fits.
5. **Worked example with mechanical check**: a fixture investigation with two parallel lines and
   two jointly confirmed causes, built through the tools, asserted by the graph checks. This is the
   epic's acceptance evidence.

Children 3 and 4 do not depend on the contract and can start now. 1 precedes 2 and 5.

## 5. Graph tools contract (child 1)

Tables in the workspace file, scoped by `workspace` like the object tables: `node(workspace, id,
kind, status)` and `edge(workspace, from_id, to_id, relation)`. Code: `workspace/graph.py`.

- `graph_link(from_id, to_id, relation, from_kind?, to_kind?, to_status?)` adds an edge, creating
  either node on first mention. A kind is read from the node, else from a hypothesis, finding or
  gap object of that id, else must be passed. `to_status` judges the target. Returns the graph.
- `graph_show()` returns `{nodes, edges, problems}`.
- Kinds: `symptom`, `hypothesis`, `assumption`, `finding`, `evidence`, `gap`. Statuses: hypothesis
  `proposed|confirmed|refuted|inconclusive|stale`; assumption `assumed|confirmed|refuted|stale`;
  the other kinds `recorded`. The graph's status is its own: it is not the `HypothesisStatus` of
  the hypothesis object (child 2 decides how the two meet).
- Endpoints: `supports` finding/evidence to hypothesis/assumption; `refutes` the same, or to
  finding/evidence (a refutation that is itself refuted is answered); `depends_on`
  hypothesis/assumption to assumption; `explains` hypothesis to symptom/hypothesis; `blocked_by`
  hypothesis/assumption to gap.
- Setting a node `refuted` marks every node reaching it through `depends_on` edges, directly or
  transitively (recursive CTE), `stale` unless already refuted or stale.
- Checks, run on every write; a write that fails one is refused and changes nothing: no cycle; a
  `confirmed` hypothesis has a `supports` edge and no unanswered `refutes` edge; no live (not
  refuted or stale) node depends on a refuted assumption. `problems` in `graph_show` lists the
  same checks and is empty for any graph the tools built.

## 6. Evidence links as edges (child 2)

- A finding's stance on a hypothesis is an edge from the finding node to the hypothesis:
  `supports` for `for`, `refutes` for `against`. `Hypothesis.evidence_for` / `evidence_against` are
  no longer stored: reads derive them from those edges, in the order linked, so existing readers
  are unchanged. Because the graph checks run on every write, a finding that refutes a hypothesis
  the graph holds `confirmed` is refused until the refutation is answered.
- `finding_create` records each plot (`panel`) and query result (`dataset` of a statistic) the
  finding cites as an `evidence` node with a `supports` edge to the finding. `supports` therefore
  also accepts a finding as its target.
- Opening a workspace file migrates lists stored by older versions into edges and empties them
  (`graph.migrate_evidence_lists`); it is idempotent.
