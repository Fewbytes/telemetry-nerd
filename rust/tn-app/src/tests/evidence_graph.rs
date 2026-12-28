//! The debugging graph (was tests/unit/test_debugging_graph.py and
//! test_debugging_investigation.py; design-docs/debugging-toolchain.md sections 3 and 4): nodes
//! and edges per workspace, stale spreading through depends_on, soundness refusals that leave
//! the graph as it was.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::kit::*;
use crate::App;
use crate::error::AppError;
use tn_model::ids::Kind;

/// A workspace's graph, its nodes named in the test's words: a name starting with `h` or `f`
/// is a hypothesis or finding object made on first mention; any other name is text the caller
/// names a symptom, assumption or evidence node with (its minted `n_` id is learned from the
/// first link). `id(name)` is what the daemon calls it.
struct G<'a> {
    app: &'a App,
    wid: String,
    ids: std::cell::RefCell<BTreeMap<String, String>>,
}

impl<'a> G<'a> {
    fn new(app: &'a App, wid: String) -> G<'a> {
        G {
            app,
            wid,
            ids: Default::default(),
        }
    }

    /// The daemon's id for `name` (the name itself for a node not linked yet).
    fn id(&self, name: &str) -> String {
        if let Some(id) = self.ids.borrow().get(name) {
            return id.clone();
        }
        if tn_model::ids::ObjRef::parse(name).is_ok() {
            return name.to_string();
        }
        let kind = match name.chars().next() {
            Some('h') => "hypothesis",
            Some('f') => "finding",
            _ => return name.to_string(),
        };
        let id = self.app.mint(if kind == "hypothesis" {
            Kind::Hypothesis
        } else {
            Kind::Finding
        });
        self.app
            .with(|con| crate::objects::insert(con, &self.wid, kind, &json!({"id": id, "statement": name}), None))
            .unwrap();
        self.ids.borrow_mut().insert(name.to_string(), id.clone());
        id
    }

    fn learn(&self, from: &str, to: &str, view: &Value) {
        let mut ids = self.ids.borrow_mut();
        ids.entry(from.to_string())
            .or_insert_with(|| s(&view["linked"]["from"]));
        ids.entry(to.to_string()).or_insert_with(|| s(&view["linked"]["to"]));
    }

    fn link(&self, from: &str, to: &str, rel: &str, fk: Option<&str>, tk: Option<&str>, ts: Option<&str>) -> Value {
        let (f, t) = (self.id(from), self.id(to));
        let view = self
            .app
            .graph_link(&self.wid, &f, &t, rel, "claude", fk, tk, ts)
            .unwrap_or_else(|e| panic!("{from} {rel} {to}: {e:?}"));
        self.learn(from, to, &view);
        view
    }

    fn show(&self) -> Value {
        self.app
            .with(|con| crate::evidence::graph_view(con, &self.wid))
            .unwrap()
    }

    fn events(&self) -> usize {
        self.app
            .with(|con| self.app.log.since(con, &self.wid, 0, 10_000))
            .unwrap()
            .len()
    }

    /// The refusal's text, names put back for ids; the graph (and the log) are asserted
    /// unchanged.
    fn refuse(&self, from: &str, to: &str, rel: &str, fk: Option<&str>, tk: Option<&str>, ts: Option<&str>) -> String {
        let (f, t) = (self.id(from), self.id(to));
        let (before, n) = (self.show(), self.events());
        let r = self.app.graph_link(&self.wid, &f, &t, rel, "claude", fk, tk, ts);
        let m = match r {
            Err(AppError::Tool(m)) => m,
            other => panic!("{from} {rel} {to}: expected a graph refusal, got {other:?}"),
        };
        assert_eq!(self.show(), before, "refused {from} {rel} {to} changed the graph");
        assert_eq!(self.events(), n, "refused {from} {rel} {to} was logged");
        let mut m = m;
        for (name, id) in self.ids.borrow().iter() {
            m = m.replace(id.as_str(), name);
        }
        m
    }

    /// Node statuses by name.
    fn statuses(&self, view: &Value) -> BTreeMap<String, String> {
        let names: BTreeMap<String, String> = self.ids.borrow().iter().map(|(n, i)| (i.clone(), n.clone())).collect();
        view["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| {
                let id = s(&n["id"]);
                (names.get(&id).cloned().unwrap_or(id), s(&n["status"]))
            })
            .collect()
    }
}

fn graph(name: &str) -> (std::sync::Arc<App>, String) {
    let app = open(name);
    let wid = app.active();
    (app, wid)
}

const H: Option<&str> = Some("hypothesis");
const A: Option<&str> = Some("assumption");
const F: Option<&str> = Some("finding");

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

#[test]
fn link_reads_kinds_starts_nodes_and_adds_each_edge_once() {
    let (app, wid) = graph("g-link");
    let g = G::new(&app, wid);
    let h = s(&app
        .hypothesis_create(&g.wid, "checkout is saturated", "claude", Value::Null)
        .unwrap()["id"]);
    let view = g.link(&h, "s1", "explains", None, Some("symptom"), None);
    assert_eq!(g.statuses(&view), map(&[(&h, "proposed"), ("s1", "recorded")]));
    assert_eq!(
        view["edges"],
        json!([{"from": h, "to": g.id("s1"), "relation": "explains"}])
    );
    assert_eq!(view["problems"], json!([]));
    let view = g.link(&h, "s1", "explains", None, None, None);
    assert_eq!(view["edges"].as_array().unwrap().len(), 1, "again: no second edge");
}

#[test]
fn refuting_an_assumption_marks_dependents_stale_through_the_chain() {
    // h1 and h2 share a1; h3 hangs off a2, which rests on a1; h4 does not
    let (app, wid) = graph("g-stale");
    let g = G::new(&app, wid);
    g.link("h1", "a1", "depends_on", H, A, None);
    g.link("h2", "a1", "depends_on", H, None, None);
    g.link("a2", "a1", "depends_on", A, None, None);
    g.link("h3", "a2", "depends_on", H, None, None);
    g.link("h4", "a3", "depends_on", H, A, None);
    let view = g.link("f1", "a1", "refutes", F, None, Some("refuted"));
    assert_eq!(
        g.statuses(&view),
        map(&[
            ("a1", "refuted"),
            ("a2", "stale"),
            ("a3", "assumed"),
            ("f1", "recorded"),
            ("h1", "stale"),
            ("h2", "stale"),
            ("h3", "stale"),
            ("h4", "proposed"),
        ])
    );
}

#[test]
fn links_that_break_the_rules_are_refused_and_rolled_back() {
    let (app, wid) = graph("g-rules");
    let g = G::new(&app, wid);
    // a cycle
    g.link("h1", "h2", "explains", H, H, None);
    g.link("h2", "h3", "explains", H, H, None);
    assert!(g.refuse("h3", "h1", "explains", H, None, None).contains("cycle"));

    // confirmed with nothing supporting it (the new node and edge roll back too)
    let w = new_workspace(&app, "2");
    let g = G::new(&app, w);
    g.link("h1", "s1", "explains", H, Some("symptom"), None);
    let m = g.refuse("f1", "h1", "refutes", F, None, Some("confirmed"));
    assert!(m.contains("nothing supports it"), "{m}");
    let view = g.link("f1", "h1", "supports", F, None, Some("confirmed"));
    assert_eq!(g.statuses(&view)["h1"], "confirmed");

    // confirmed while a standing refutation is unanswered
    let w = new_workspace(&app, "3");
    let g = G::new(&app, w);
    g.link("f1", "h1", "supports", F, H, Some("confirmed"));
    let m = g.refuse("f2", "h1", "refutes", F, None, None);
    assert!(m.contains("f2 refutes it"), "{m}");
    g.link("f3", "f2", "refutes", F, F, None);
    let view = g.link("f2", "h1", "refutes", None, None, None);
    assert_eq!(g.statuses(&view)["h1"], "confirmed");

    // depending on a refuted assumption
    let w = new_workspace(&app, "4");
    let g = G::new(&app, w);
    g.link("f1", "a1", "refutes", F, A, Some("refuted"));
    let m = g.refuse("h1", "a1", "depends_on", H, None, None);
    assert!(m.contains("h1 depends_on a1, which is refuted"), "{m}");

    // endpoint kinds, an unknown id, a status the kind does not have, a bad relation
    let w = new_workspace(&app, "5");
    let g = G::new(&app, w);
    let m = g.refuse("h1", "a1", "supports", H, A, None);
    assert!(
        m.contains("supports links evidence/finding to assumption/finding/hypothesis"),
        "{m}"
    );
    assert!(
        g.refuse("zz9", "a1", "refutes", None, A, None)
            .contains("passing its kind")
    );
    let m = g.refuse("h1", "a1", "depends_on", H, A, Some("proposed"));
    assert!(m.contains("the status of kind assumption is one of assumed"), "{m}");
    let m = g.refuse("h1", "a1", "causes", H, A, None);
    assert!(m.contains("relation must be one of"), "{m}");
    g.link("h1", "a1", "depends_on", H, A, None);
    let m = g.refuse("h1", "a2", "depends_on", Some("assumption"), A, None);
    assert!(m.contains("h1 is already a hypothesis, not a assumption"), "{m}");
}

#[test]
fn the_graph_is_per_workspace_and_kinds_are_read_from_objects() {
    let (app, wid) = graph("g-scope");
    let g = G::new(&app, wid);
    g.link("h1", "a1", "depends_on", H, A, None);
    let m = g.refuse("a1", "h1", "depends_on", None, None, None);
    assert!(
        m.contains("depends_on links assumption/hypothesis to assumption"),
        "{m}"
    );
    let (h1, a1) = (g.id("h1"), g.id("a1"));
    assert!(a1.starts_with("n_"), "a named node gets a minted id: {a1}");
    assert_eq!(
        g.show(),
        json!({
            "nodes": [{"id": h1, "kind": "hypothesis", "status": "proposed"},
                      {"id": a1, "kind": "assumption", "status": "assumed", "label": "a1"}],
            "edges": [{"from": h1, "to": a1, "relation": "depends_on"}],
            "problems": [],
        })
    );
    // the same words with the same kind name the same node again
    let again = g
        .app
        .graph_link(&g.wid, &h1, "a1", "depends_on", "claude", None, A, None)
        .unwrap();
    assert_eq!(again["linked"]["to"], json!(a1));
    assert_eq!(again["nodes"].as_array().unwrap().len(), 2);
    let gap = app
        .gap_create(&g.wid, &json!({"missing_signal": "m", "needed_for": "n"}), "claude")
        .unwrap();
    let view = g.link("h1", &gap, "blocked_by", None, None, None);
    assert!(
        g.statuses(&view).contains_key(&gap),
        "a gap's kind comes from its object"
    );
    let w2 = new_workspace(&app, "w2");
    let other = G::new(&app, w2);
    assert_eq!(other.show()["nodes"], json!([]));
    // the same words in another workspace name other nodes: refuting this a1 stales nothing there
    other.link("h1", "a1", "depends_on", H, A, None);
    let mine = g.link("f9", "a1", "refutes", F, None, Some("refuted"));
    assert_eq!(g.statuses(&mine)["h1"], "stale");
    assert_eq!(other.statuses(&other.show())["h1"], "proposed");
    assert_eq!(other.statuses(&other.show())["a1"], "assumed");
    // a graph write on the Charts page is refused
    let charts = app.with(|con| crate::workspaces::ensure_charts(&app, con)).unwrap().id;
    let r = app.graph_link(&charts, &g.id("h1"), "a1", "depends_on", "claude", H, A, None);
    assert!(matches!(r, Err(AppError::Invalid(m)) if m.contains("Charts page")));
}

const SYMPTOM: &str = "checkout-p99-high";
const POOL_LINE: &str = "h-db-pool-saturated";
const GC_LINE: &str = "h-gc-pauses";
const SHARED: &str = "a-traffic-is-normal";

#[test]
fn two_lines_confirm_two_causes_and_a_refuted_shared_assumption_stales_both() {
    // the acceptance investigation (debugging-toolchain section 4, child 5): two competing
    // hypotheses for one symptom, each with its own assumption and finding, both resting on
    // "traffic is the usual profile"; both confirmed: the symptom has two causes
    let (app, wid) = graph("g-two-lines");
    let g = G::new(&app, wid);
    for (line, own, finding) in [
        (POOL_LINE, "a-pool-size-is-default", "f-pool-wait-correlates"),
        (GC_LINE, "a-heap-is-default", "f-gc-pause-correlates"),
    ] {
        g.link(line, SYMPTOM, "explains", H, Some("symptom"), None);
        g.link(line, own, "depends_on", None, A, None);
        g.link(line, SHARED, "depends_on", None, A, None);
        g.link(&format!("p-{finding}"), finding, "supports", Some("evidence"), F, None);
        g.link(finding, line, "supports", F, None, Some("confirmed"));
    }
    let view = g.show();
    assert_eq!(view["problems"], json!([]));
    let st = g.statuses(&view);
    assert_eq!(
        (st[POOL_LINE].as_str(), st[GC_LINE].as_str()),
        ("confirmed", "confirmed")
    );
    let explained: std::collections::BTreeSet<String> = view["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "explains" && e["to"] == json!(g.id(SYMPTOM)))
        .map(|e| s(&e["from"]))
        .collect();
    assert_eq!(explained, [g.id(POOL_LINE), g.id(GC_LINE)].into());
    // refuting the shared assumption stales both lines and keeps their own assumptions
    let view = g.link("f-traffic-was-a-spike", SHARED, "refutes", F, None, Some("refuted"));
    let after = g.statuses(&view);
    assert_eq!((after[POOL_LINE].as_str(), after[GC_LINE].as_str()), ("stale", "stale"));
    assert_eq!(after["a-pool-size-is-default"], "assumed");
    assert_eq!(after["a-heap-is-default"], "assumed");
    assert_eq!(view["problems"], json!([]));
    // a line cannot depend on the refuted shared assumption again
    let m = g.refuse("h-new-line", SHARED, "depends_on", H, None, None);
    assert!(m.contains("refuted"), "{m}");
}
