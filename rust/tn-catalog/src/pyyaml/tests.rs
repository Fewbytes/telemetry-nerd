//! `safe_load` against PyYAML 6.0.3's answers (recorded from Python; the differential fuzz
//! that checked thousands more is not committed).

use super::{LoadError, safe_load};

fn load(t: &str) -> String {
    match safe_load(t) {
        Ok((doc, v)) => match doc.repr(&v) {
            Ok(r) => format!("OK {r}"),
            Err(e) => format!("NOTPORTED {e:?}"),
        },
        Err(LoadError::Yaml(m)) => format!("YAML {m}"),
        Err(LoadError::Value(m)) => format!("VALUE {m}"),
        Err(LoadError::Crash(m)) => format!("CRASH {m}"),
        Err(LoadError::NotPorted(m)) => format!("NOTPORTED {m}"),
    }
}

const CASES: &[(&str, &str)] = &[
    (
        "a: yes\nb: No\nc: on\nd: OFF\ne: ~\nf: null\ng:",
        "OK {'a': True, 'b': False, 'c': True, 'd': False, 'e': None, 'f': None, 'g': None}",
    ),
    (
        "a: 0o17\nb: 017\nc: 0x1F\nd: 0b101\ne: 1_000\nf: 190:20:30\ng: 1:20.5\nh: -0\ni: +12",
        "OK {'a': '0o17', 'b': 15, 'c': 31, 'd': 5, 'e': 1000, 'f': 685230, 'g': 80.5, 'h': 0, 'i': 12}",
    ),
    (
        "a: 1.5\nb: .5\nc: 1.\nd: 1e5\ne: 1.0e+5\nf: .inf\ng: -.Inf\nh: .NaN\ni: 1_0.5",
        "OK {'a': 1.5, 'b': 0.5, 'c': 1.0, 'd': '1e5', 'e': 100000.0, 'f': inf, 'g': -inf, 'h': nan, 'i': 10.5}",
    ),
    (
        "a: 2001-12-14\nb: 2001-12-14t21:59:43.10-05:00\nc: 2001-12-14 21:59:43.1234567 +5\nd: 2001-12-14T21:59:43Z",
        "OK {'a': datetime.date(2001, 12, 14), 'b': datetime.datetime(2001, 12, 14, 21, 59, 43, 100000, tzinfo=datetime.timezone(datetime.timedelta(days=-1, seconds=68400))), 'c': datetime.datetime(2001, 12, 14, 21, 59, 43, 123456, tzinfo=datetime.timezone(datetime.timedelta(seconds=18000))), 'd': datetime.d",
    ),
    ("a: &x [1, 2]\nb: *x", "OK {'a': [1, 2], 'b': [1, 2]}"),
    (
        "a: &x {k: v}\nb:\n  <<: *x\n  j: 2",
        "OK {'a': {'k': 'v'}, 'b': {'k': 'v', 'j': 2}}",
    ),
    ("a: &a [*a]", "OK {'a': [[...]]}"),
    ("a: 1\na: 2", "OK {'a': 2}"),
    ("{a: 1, a: 2, b: 3}", "OK {'a': 2, 'b': 3}"),
    ("1: a\n1.0: b\ntrue: c", "OK {1: 'c'}"),
    (
        "a: &b {x: 1}\nc: {<<: [*b, {y: 2}], z: 3}",
        "OK {'a': {'x': 1}, 'c': {'y': 2, 'x': 1, 'z': 3}}",
    ),
    ("a: !!str 12", "OK {'a': '12'}"),
    ("a: !!binary aGVsbG8=", "OK {'a': b'hello'}"),
    ("a: !!set {x}", "OK {'a': {'x'}}"),
    ("a: !!omap [a: 1, b: 2]", "OK {'a': [('a', 1), ('b', 2)]}"),
    ("a: !!pairs [a: 1, a: 2]", "OK {'a': [('a', 1), ('a', 2)]}"),
    ("a: |\n  x\n  y\n", "OK {'a': 'x\\ny\\n'}"),
    ("a: >\n  x\n  y\n\n  z\n", "OK {'a': 'x y\\nz\\n'}"),
    ("a: \"\\x41\\u00e9\\U0001F600\"", "OK {'a': 'A\u{e9}\u{1f600}'}"),
    ("a: 'it''s'", "OK {'a': \"it's\"}"),
    (
        "a: 123456789012345678901234567890",
        "OK {'a': 123456789012345678901234567890}",
    ),
    ("a: 1e400", "OK {'a': '1e400'}"),
    ("a: 2000-02-29", "OK {'a': datetime.date(2000, 2, 29)}"),
    ("a: [1, 2", "YAML while parsing a flow sequence"),
    ("a: {b: 1", "YAML while parsing a flow mapping"),
    ("a: 'x", "YAML while scanning a quoted scalar"),
    ("a: *nope", "YAML found undefined alias 'nope'"),
    ("a: &x 1\nb: &x 2", "YAML found duplicate anchor 'x'; first occurrence"),
    ("a: b: c", "YAML mapping values are not allowed here"),
    ("\ta: 1", "YAML while scanning for the next token"),
    ("a: @x", "YAML while scanning for the next token"),
    (
        "a: \u{1}",
        "YAML unacceptable character #x0001: special characters are not allowed",
    ),
    ("--- a\n--- b", "YAML expected a single document in the stream"),
    (
        "%YAML 2.0\n--- a",
        "YAML found incompatible YAML document (version 1.* is required)",
    ),
    ("a: !foo x", "YAML could not determine a constructor for the tag '!foo'"),
    ("a: \"\\q\"", "YAML while scanning a double-quoted scalar"),
    ("a:\n- 1\n - 2", "OK {'a': ['1 - 2']}"),
    (
        "a: 2001-02-30",
        "VALUE day 30 must be in range 1..28 for month 2 in year 2001",
    ),
    ("a: !!int x", "VALUE invalid literal for int() with base 10: 'x'"),
    ("a: !!bool x", "CRASH KeyError: 'x'"),
    ("a: !!int ''", "CRASH IndexError: string index out of range"),
    (
        "a: !!timestamp {=: x}",
        "CRASH TypeError: expected string or bytes-like object, got 'list'",
    ),
    (
        "a: !!binary abc",
        "YAML failed to decode base64 data: Incorrect padding",
    ),
    ("a: !!float x", "VALUE could not convert string to float: 'x'"),
];

#[test]
fn reads_as_pyyaml_does() {
    for (text, want) in CASES {
        let got = load(text);
        assert!(got.starts_with(want), "{text:?}\n got: {got}\nwant: {want}");
    }
}

#[test]
fn what_is_not_reproduced_refuses() {
    for t in ["a: \"\\ud800\"", "a: !!set {x, y}", &"[".repeat(300)] {
        assert!(load(t).starts_with("NOTPORTED"), "{t:?}: {}", load(t));
    }
}
