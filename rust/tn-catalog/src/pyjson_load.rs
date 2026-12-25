//! `json.loads(text)` as Python reads it (the C scanner, strict): NaN, Infinity and -Infinity,
//! integers of any size (past 4300 digits `int()` raises ValueError, which a caller catching
//! ValueError reads as invalid JSON), floats that overflow to inf, duplicate keys (the last
//! value at the first key's place). Not reproduced (`PyErr::NotPorted`): strings holding a lone
//! surrogate escape, and nesting deeper than 200 levels (there Python's recursion limit decides).

use std::rc::Rc;

use crate::pyint::{float_from_str, int_from_str};
use crate::pyval::{Doc, Obj, PyErr, V};

const MAX_DEPTH: usize = 200;

/// `json.loads(text)`: Ok(None) where Python raises ValueError (JSONDecodeError included).
pub fn loads(text: &str) -> Result<Option<(Doc, V)>, PyErr> {
    let mut p = J {
        s: text.as_bytes(),
        i: 0,
        doc: Doc::default(),
        depth: 0,
    };
    p.ws();
    let v = match p.value()? {
        Some(v) => v,
        None => return Ok(None),
    };
    p.ws();
    if p.i != p.s.len() {
        return Ok(None);
    }
    Ok(Some((p.doc, v)))
}

struct J<'a> {
    s: &'a [u8],
    i: usize,
    doc: Doc,
    depth: usize,
}

type R = Result<Option<V>, PyErr>;

impl J<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn lit(&mut self, word: &str) -> bool {
        if self.s[self.i..].starts_with(word.as_bytes()) {
            self.i += word.len();
            return true;
        }
        false
    }

    fn value(&mut self) -> R {
        let Some(&c) = self.s.get(self.i) else { return Ok(None) };
        match c {
            b'"' => Ok(self.string()?.map(|s| V::Str(Rc::from(s)))),
            b'{' => self.nested(true),
            b'[' => self.nested(false),
            b'n' if self.lit("null") => Ok(Some(V::None)),
            b't' if self.lit("true") => Ok(Some(V::Bool(true))),
            b'f' if self.lit("false") => Ok(Some(V::Bool(false))),
            b'N' if self.lit("NaN") => Ok(Some(V::Float(f64::NAN))),
            b'I' if self.lit("Infinity") => Ok(Some(V::Float(f64::INFINITY))),
            b'-' if self.s[self.i..].starts_with(b"-Infinity") => {
                self.i += 9;
                Ok(Some(V::Float(f64::NEG_INFINITY)))
            }
            b'-' | b'0'..=b'9' => Ok(self.number()),
            _ => Ok(None),
        }
    }

    fn number(&mut self) -> Option<V> {
        let start = self.i;
        let digits = |j: &mut J| {
            let at = j.i;
            while j.i < j.s.len() && j.s[j.i].is_ascii_digit() {
                j.i += 1;
            }
            j.i - at
        };
        if self.s[self.i] == b'-' {
            self.i += 1;
        }
        match self.s.get(self.i) {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                digits(self);
            }
            _ => {
                self.i = start;
                return None;
            }
        }
        let int_end = self.i;
        let mut float = false;
        if self.s.get(self.i) == Some(&b'.') && self.s.get(self.i + 1).is_some_and(u8::is_ascii_digit) {
            self.i += 1;
            digits(self);
            float = true;
        }
        if matches!(self.s.get(self.i), Some(b'e' | b'E')) {
            let save = self.i;
            self.i += 1;
            if matches!(self.s.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if digits(self) == 0 {
                self.i = save;
            } else {
                float = true;
            }
        }
        let text = std::str::from_utf8(&self.s[start..self.i]).unwrap_or("");
        if float {
            return float_from_str(text).ok().map(V::Float);
        }
        let _ = int_end;
        int_from_str(text, 10).ok().map(|i| V::Int(Rc::new(i)))
    }

    fn hex4(&mut self) -> Option<u32> {
        let h = self.s.get(self.i..self.i + 4)?;
        let v = u32::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok()?;
        if !h.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        self.i += 4;
        Some(v)
    }

    fn string(&mut self) -> Result<Option<String>, PyErr> {
        self.i += 1;
        let mut out = String::new();
        loop {
            let Some(&c) = self.s.get(self.i) else { return Ok(None) };
            match c {
                b'"' => {
                    self.i += 1;
                    return Ok(Some(out));
                }
                0..=0x1f => return Ok(None),
                b'\\' => {
                    self.i += 1;
                    let Some(&e) = self.s.get(self.i) else { return Ok(None) };
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\x08'),
                        b'f' => out.push('\x0c'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let Some(u) = self.hex4() else { return Ok(None) };
                            let mut code = u;
                            if (0xD800..0xDC00).contains(&u) && self.s[self.i..].starts_with(b"\\u") {
                                let save = self.i;
                                self.i += 2;
                                match self.hex4() {
                                    Some(l) if (0xDC00..0xE000).contains(&l) => {
                                        code = 0x10000 + ((u - 0xD800) << 10) + (l - 0xDC00);
                                    }
                                    _ => self.i = save,
                                }
                            }
                            match char::from_u32(code) {
                                Some(ch) => out.push(ch),
                                None => {
                                    return Err(PyErr::NotPorted(
                                        "JSON with a lone surrogate escape (\\ud800-\\udfff)".into(),
                                    ));
                                }
                            }
                        }
                        _ => return Ok(None),
                    }
                }
                _ => {
                    // a run of plain characters (the text is valid UTF-8)
                    let start = self.i;
                    while self.i < self.s.len() && !matches!(self.s[self.i], b'"' | b'\\' | 0..=0x1f) {
                        self.i += 1;
                    }
                    out.push_str(std::str::from_utf8(&self.s[start..self.i]).unwrap_or(""));
                }
            }
        }
    }

    fn nested(&mut self, object: bool) -> R {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(PyErr::NotPorted(format!("JSON nested deeper than {MAX_DEPTH} levels")));
        }
        self.i += 1;
        let close = if object { b'}' } else { b']' };
        let mut items: Vec<V> = Vec::new();
        let mut pairs: Vec<(V, V)> = Vec::new();
        self.ws();
        if self.s.get(self.i) == Some(&close) {
            self.i += 1;
        } else {
            loop {
                if object {
                    if self.s.get(self.i) != Some(&b'"') {
                        return Ok(None);
                    }
                    let Some(k) = self.string()? else { return Ok(None) };
                    self.ws();
                    if self.s.get(self.i) != Some(&b':') {
                        return Ok(None);
                    }
                    self.i += 1;
                    self.ws();
                    let Some(v) = self.value()? else { return Ok(None) };
                    match pairs.iter().position(|(x, _)| x.as_str() == Some(&k)) {
                        Some(j) => pairs[j].1 = v,
                        None => pairs.push((V::Str(Rc::from(k)), v)),
                    }
                } else {
                    let Some(v) = self.value()? else { return Ok(None) };
                    items.push(v);
                }
                self.ws();
                match self.s.get(self.i) {
                    Some(b',') => {
                        self.i += 1;
                        self.ws();
                    }
                    Some(&c) if c == close => {
                        self.i += 1;
                        break;
                    }
                    _ => return Ok(None),
                }
            }
        }
        self.depth -= 1;
        Ok(Some(self.doc.alloc(if object {
            Obj::Dict(pairs)
        } else {
            Obj::List(items)
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repr(t: &str) -> Option<String> {
        loads(t).unwrap().map(|(d, v)| d.repr(&v).unwrap())
    }

    #[test]
    fn reads_as_python_does() {
        assert_eq!(
            repr(r#" {"a": [1, 2.5, NaN, -Infinity, 1e400], "a": "x", "b": "\ud83d\ude00\u00e9"} "#).as_deref(),
            Some("{'a': 'x', 'b': '😀é'}")
        );
        assert_eq!(
            repr("123456789012345678901234567890").as_deref(),
            Some("123456789012345678901234567890")
        );
        for bad in [
            "",
            "01",
            "[1,]",
            "{\"a\" 1}",
            "\"a\nb\"",
            "[1] x",
            "-",
            "1.",
            "\u{feff}1",
            "'a'",
        ] {
            assert_eq!(repr(bad), None, "{bad:?}");
        }
        assert!(loads(r#""\ud800""#).is_err());
    }
}
