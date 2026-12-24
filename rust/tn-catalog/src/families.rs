//! Name-template detection (port of `catalog/families.py`): collapse names that encode a
//! dimension in the metric name (`airflow_ti_finish_<dag>_<task>_<state>`) into one family with
//! a fixed prefix and suffix and one slot. Pure and deterministic; iteration orders (and so the
//! float sums of the mutual information) follow Python's dict and Counter insertion order.

use indexmap::IndexMap;

pub const SEP: &str = "_";
pub const SLOT: &str = "*";
pub const MIN_SUPPORT: usize = 20;
pub const MIN_DISTINCT: usize = 20;
pub const MAX_ENUM: usize = 16;
pub const SMALL_ENUM: usize = 4;
pub const COVERAGE: f64 = 0.95;
pub const MIN_INFO: f64 = 0.1;
pub const MIN_SLOT_TOKENS: usize = 2;
pub const MIN_FIXED: usize = 3;
pub const MIN_PREFIX: usize = 2;

#[derive(Clone, Debug, PartialEq)]
pub struct Family {
    /// e.g. airflow_ti_finish_*_removed
    pub template: String,
    pub prefix: Vec<String>,
    pub suffix: Vec<String>,
    pub members: usize,
    /// distinct dimension values
    pub distinct: usize,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Detection {
    pub families: Vec<Family>,
    /// member name -> (template, dimension), in detection order
    pub assignment: IndexMap<String, (String, String)>,
}

pub fn template_of(prefix: &[String], suffix: &[String]) -> String {
    let mut parts: Vec<&str> = prefix.iter().map(String::as_str).collect();
    parts.push(SLOT);
    parts.extend(suffix.iter().map(String::as_str));
    parts.join(SEP)
}

type Counter<K> = IndexMap<K, usize>;

fn count<K: std::hash::Hash + Eq>(it: impl IntoIterator<Item = K>) -> Counter<K> {
    let mut c = IndexMap::new();
    for k in it {
        *c.entry(k).or_insert(0) += 1;
    }
    c
}

/// Normalised mutual information of a joint count table (0 independent, 1 determined).
fn info(pairs: &Counter<(&str, &str)>) -> f64 {
    let n: usize = pairs.values().sum();
    if n == 0 {
        return 0.0;
    }
    let mut px: Counter<&str> = IndexMap::new();
    let mut py: Counter<&str> = IndexMap::new();
    for ((x, y), c) in pairs {
        *px.entry(x).or_insert(0) += c;
        *py.entry(y).or_insert(0) += c;
    }
    let nf = n as f64;
    let h = |d: &Counter<&str>| -> f64 {
        let mut s = 0.0;
        for c in d.values() {
            let p = *c as f64 / nf;
            s += p * p.ln();
        }
        -s
    };
    let (hx, hy) = (h(&px), h(&py));
    if hx.min(hy) == 0.0 {
        return 0.0;
    }
    let mut mi = 0.0;
    for ((x, y), c) in pairs {
        let num = (*c * n) as f64;
        let den = (px[x] * py[y]) as f64;
        mi += *c as f64 / nf * (num / den).ln();
    }
    mi / hx.min(hy)
}

enum Kind {
    Const(String),
    Split(Vec<String>),
    Slot,
}

fn decide<'a>(
    vals: &Counter<&'a str>,
    other_pairs: &dyn Fn() -> Counter<(&'a str, &'a str)>,
    min_support: usize,
    max_enum: usize,
) -> Kind {
    let total: usize = vals.values().sum();
    let frequent: Vec<&str> = vals
        .iter()
        .filter(|(_, c)| **c >= min_support)
        .map(|(v, _)| *v)
        .collect();
    let covered: usize = frequent.iter().map(|v| vals[v]).sum();
    if frequent.is_empty() || (covered as f64) < COVERAGE * total as f64 {
        return Kind::Slot;
    }
    if frequent.len() == 1 {
        return Kind::Const(frequent[0].to_string());
    }
    let sorted = || {
        let mut s: Vec<String> = frequent.iter().map(|v| v.to_string()).collect();
        s.sort();
        s
    };
    if frequent.len() <= SMALL_ENUM {
        return Kind::Split(sorted());
    }
    if frequent.len() <= max_enum && info(&other_pairs()) >= MIN_INFO {
        return Kind::Split(sorted());
    }
    Kind::Slot
}

pub fn detect<S: AsRef<str>>(names: &[S]) -> Detection {
    detect_with(names, MIN_SUPPORT, MIN_DISTINCT, MAX_ENUM)
}

pub fn detect_with<S: AsRef<str>>(names: &[S], min_support: usize, min_distinct: usize, max_enum: usize) -> Detection {
    let mut toks: IndexMap<String, Vec<String>> = IndexMap::new();
    for n in names {
        let n = n.as_ref();
        let t: Vec<String> = n.split(SEP).map(String::from).collect();
        if t.len() >= 3 {
            toks.insert(n.to_string(), t);
        }
    }
    let mut by_ns: IndexMap<&str, Vec<&str>> = IndexMap::new();
    for (n, t) in &toks {
        by_ns.entry(t[0].as_str()).or_default().push(n.as_str());
    }
    let mut namespaces: Vec<&str> = by_ns.keys().copied().collect();
    namespaces.sort();

    let tok = |n: &str| -> &Vec<String> { &toks[n] };
    let mut families: Vec<Family> = Vec::new();
    let mut assignment: IndexMap<String, (String, String)> = IndexMap::new();
    for ns in namespaces {
        let mut stack: Vec<(Vec<&str>, usize, usize)> = vec![(by_ns[ns].clone(), 1, 0)];
        while let Some((mut group, mut p, mut s)) = stack.pop() {
            loop {
                let live: Vec<&str> = group.iter().copied().filter(|n| tok(n).len() > p + s).collect();
                if live.len() < min_support {
                    break;
                }
                let deep: Vec<&str> = live.iter().copied().filter(|n| tok(n).len() > p + s + 1).collect();
                if (deep.len() as f64) < live.len() as f64 * COVERAGE || deep.len() < min_support {
                    finalize(
                        &live,
                        &toks,
                        p,
                        s,
                        min_support,
                        min_distinct,
                        &mut families,
                        &mut assignment,
                    );
                    break;
                }
                let at_p = |n: &str| tok(n)[p].as_str();
                let at_s = |n: &str| {
                    let t = tok(n);
                    t[t.len() - (s + 1)].as_str()
                };
                let pre = count(deep.iter().map(|n| at_p(n)));
                let suf = count(deep.iter().map(|n| at_s(n)));
                let joint = || count(deep.iter().map(|n| (at_p(n), at_s(n))));
                let kp = decide(&pre, &joint, min_support, max_enum);
                let ks = decide(&suf, &joint, min_support, max_enum);
                match (kp, ks) {
                    (Kind::Const(v), _) => {
                        group = deep.iter().copied().filter(|n| at_p(n) == v).collect();
                        p += 1;
                    }
                    (_, Kind::Const(v)) => {
                        group = deep.iter().copied().filter(|n| at_s(n) == v).collect();
                        s += 1;
                    }
                    (Kind::Split(vp), _) => {
                        for v in vp {
                            stack.push((deep.iter().copied().filter(|n| at_p(n) == v).collect(), p + 1, s));
                        }
                        break;
                    }
                    (_, Kind::Split(vs)) => {
                        for v in vs {
                            stack.push((deep.iter().copied().filter(|n| at_s(n) == v).collect(), p, s + 1));
                        }
                        break;
                    }
                    _ => {
                        finalize(
                            &live,
                            &toks,
                            p,
                            s,
                            min_support,
                            min_distinct,
                            &mut families,
                            &mut assignment,
                        );
                        break;
                    }
                }
            }
        }
    }
    families.sort_by(|a, b| a.template.cmp(&b.template));
    Detection { families, assignment }
}

#[allow(clippy::too_many_arguments)]
fn finalize(
    live: &[&str],
    toks: &IndexMap<String, Vec<String>>,
    p: usize,
    s: usize,
    min_support: usize,
    min_distinct: usize,
    families: &mut Vec<Family>,
    assignment: &mut IndexMap<String, (String, String)>,
) {
    if p < MIN_PREFIX || p + s < MIN_FIXED {
        return;
    }
    let dims: IndexMap<&str, String> = live
        .iter()
        .map(|n| {
            let t = &toks[*n];
            (*n, t[p..t.len() - s].join(SEP))
        })
        .collect();
    let distinct = dims.values().collect::<std::collections::HashSet<_>>().len();
    if live.len() < min_support || distinct < min_distinct {
        return;
    }
    let multi = live
        .iter()
        .filter(|n| toks[**n].len() - p - s >= MIN_SLOT_TOKENS)
        .count();
    if (multi as f64) < live.len() as f64 / 2.0 {
        return;
    }
    let first = &toks[live[0]];
    let suffix: Vec<String> = if s > 0 {
        first[first.len() - s..].to_vec()
    } else {
        Vec::new()
    };
    let prefix: Vec<String> = first[..p].to_vec();
    let template = template_of(&prefix, &suffix);
    families.push(Family {
        template: template.clone(),
        prefix,
        suffix,
        members: live.len(),
        distinct,
    });
    for (n, d) in dims {
        assignment.insert(n.to_string(), (template.clone(), d));
    }
}
