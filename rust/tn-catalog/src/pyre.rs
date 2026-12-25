//! Python `re` patterns, read as `re/_parser.py` (Python 3.14) reads them and turned into Rust
//! `regex` syntax, and `Match.expand` templates as `parse_template` reads them.
//!
//! [`compile`] says what `re.compile(pattern)` does: an error (`re.error`, as the collector
//! config extractor needs only to know a pattern is invalid), a crash (`OverflowError` for a
//! repeat count past MAXREPEAT), or a pattern. A pattern holds its Rust translation, or why it
//! has none: lookarounds, backreferences, conditionals, atomic groups and possessive repeats have
//! no Rust equivalent, and `\N{...}` names and non-ASCII group names are not read here (whether
//! Python accepts them is not decided). Matching semantics are Python's for what translates:
//! `\d`, `\w`, `\s` and `\b` are Python's Unicode classes, `$` (outside MULTILINE) also matches
//! before a final newline (a subject ending in `\n` is refused).

use std::collections::HashMap;

use regex::Regex;

use crate::pyint::decimal_value;
use crate::pyval::{PyErr, crash};
use tn_model::pyjson::repr_str;

const MAXREPEAT: u64 = 4_294_967_295;
const MAXGROUPS: usize = 1_073_741_823;

/// Python's `str` classes (as `context.rs` spells them).
const SPACE: &str = r"[\s\x1c-\x1f]";
const NOT_SPACE: &str = r"[^\s\x1c-\x1f]";
const WORD: &str = r"[\p{L}\p{N}_]";
const NOT_WORD: &str = r"[^\p{L}\p{N}_]";

const F_I: u32 = 2;
const F_M: u32 = 8;
const F_S: u32 = 16;
const F_X: u32 = 64;
const F_A: u32 = 256;
const F_U: u32 = 32;
const F_L: u32 = 4;

fn flag(c: char) -> Option<u32> {
    Some(match c {
        'i' => F_I,
        'L' => F_L,
        'm' => F_M,
        's' => F_S,
        'x' => F_X,
        'a' => F_A,
        'u' => F_U,
        _ => return None,
    })
}

/// What `re.compile(pattern)` gives.
#[derive(Debug)]
pub enum Compiled {
    /// `re.error`
    Invalid,
    /// a pattern; `Err(why)` where it does not translate
    Ok(Result<Pattern, String>),
    /// validity not decided here (why)
    Unknown(String),
}

#[derive(Debug)]
pub struct Pattern {
    re: Regex,
    /// `pattern.groups`
    pub groups: usize,
    pub names: HashMap<String, usize>,
    /// a `$` outside MULTILINE
    dollar: bool,
    /// `\b`/`\B` with Unicode word characters
    unicode_boundary: bool,
}

#[derive(Debug)]
enum Fail {
    Invalid,
    Crash(String),
    Unknown(String),
}

/// `re.compile(pattern)`; Err where Python raises outside `re.error` (OverflowError, ValueError).
pub fn compile(pattern: &str) -> Result<Compiled, PyErr> {
    let mut p = P {
        s: pattern.chars().collect(),
        i: 0,
        flags: 0,
        groups: 1,
        open: vec![],
        names: HashMap::new(),
        untranslatable: None,
        dollar: false,
        unicode_boundary: false,
        depth: 0,
    };
    match p.parse() {
        Err(Fail::Invalid) => Ok(Compiled::Invalid),
        Err(Fail::Crash(m)) => Err(PyErr::Crash(m)),
        Err(Fail::Unknown(m)) => Ok(Compiled::Unknown(m)),
        Ok(body) => {
            if p.flags & F_A != 0 && p.flags & F_U != 0 {
                return Err(PyErr::Value("ASCII and UNICODE flags are incompatible".into()));
            }
            if let Some(why) = p.untranslatable {
                return Ok(Compiled::Ok(Err(why)));
            }
            let global = if p.flags & F_I != 0 { "(?i)" } else { "" };
            Ok(Compiled::Ok(
                Regex::new(&format!(r"{global}\A(?:{body})\z"))
                    .map(|re| Pattern {
                        re,
                        groups: p.groups - 1,
                        names: p.names,
                        dollar: p.dollar,
                        unicode_boundary: p.unicode_boundary,
                    })
                    .map_err(|e| format!("the Rust regex engine does not take it ({e})")),
            ))
        }
    }
}

/// `re.fullmatch(pattern, name)`: each group's text (None: it did not take part).
pub fn fullmatch(p: &Pattern, name: &str) -> Result<Option<Vec<Option<String>>>, String> {
    if p.dollar && name.ends_with('\n') {
        return Err("`$` against a name that ends in a newline".into());
    }
    if p.unicode_boundary && !name.is_ascii() {
        return Err(r"`\b` against a name with non-ASCII characters".into());
    }
    Ok(p.re.captures(name).map(|c| {
        (0..=p.groups)
            .map(|g| c.get(g).map(|m| m.as_str().to_string()))
            .collect()
    }))
}

/// A `parse_template` error: `re.error`'s text with its position.
fn template_error(template: &[char], msg: &str, pos: usize) -> PyErr {
    let mut m = format!("{msg} at position {pos}");
    if template.contains(&'\n') {
        let line = template[..pos].iter().filter(|c| **c == '\n').count() + 1;
        let col = pos - template[..pos].iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1) + 1;
        m = format!("{m} (line {line}, column {col})");
    }
    crash("PatternError", m)
}

/// `match.expand(template)`; Err where Python raises (`re.error` is a crash here: nothing
/// catches it).
pub fn expand(p: &Pattern, groups: &[Option<String>], template: &str) -> Result<String, PyErr> {
    let s: Vec<char> = template.chars().collect();
    // Tokenizer: a backslash takes the next character with it
    let mut i = 0;
    let next = |i: &mut usize| -> Result<Option<String>, PyErr> {
        let Some(&c) = s.get(*i) else { return Ok(None) };
        if c == '\\' {
            let Some(&d) = s.get(*i + 1) else {
                return Err(template_error(&s, "bad escape (end of pattern)", s.len() - 1));
            };
            *i += 2;
            return Ok(Some(format!("\\{d}")));
        }
        *i += 1;
        Ok(Some(c.to_string()))
    };
    let peek = |i: usize| -> Option<char> { s.get(i).copied() };
    let mut out = String::new();
    let addgroup = |out: &mut String, index: usize, at: usize| -> Result<(), PyErr> {
        if index > p.groups {
            return Err(template_error(&s, &format!("invalid group reference {index}"), at));
        }
        out.push_str(groups.get(index).cloned().flatten().as_deref().unwrap_or(""));
        Ok(())
    };
    while let Some(this) = next(&mut i)? {
        let mut cs = this.chars();
        if cs.next() != Some('\\') {
            out.push_str(&this);
            continue;
        }
        let c = cs.next().unwrap();
        if c == 'g' {
            if peek(i) != Some('<') {
                return Err(template_error(&s, "missing <", i));
            }
            i += 1;
            // getuntil(">", "group name")
            let mut name = String::new();
            loop {
                let Some(c) = next(&mut i)? else {
                    if name.is_empty() {
                        return Err(template_error(&s, "missing group name", i));
                    }
                    return Err(template_error(
                        &s,
                        "missing >, unterminated name",
                        i - name.chars().count(),
                    ));
                };
                if c == ">" {
                    if name.is_empty() {
                        return Err(template_error(&s, "missing group name", i - 1));
                    }
                    break;
                }
                name.push_str(&c);
            }
            let len = name.chars().count();
            let index = if !name.is_empty() && name.chars().all(|c| c.is_ascii_digit()) {
                let index: usize = name.parse().unwrap_or(usize::MAX);
                if index >= MAXGROUPS {
                    return Err(template_error(
                        &s,
                        &format!("invalid group reference {index}"),
                        i - len - 1,
                    ));
                }
                index
            } else {
                if !ascii_identifier(&name) {
                    if name.is_ascii() || name.chars().all(|c| decimal_value(c).is_some()) {
                        return Err(template_error(
                            &s,
                            &format!("bad character in group name {}", repr_str(&name)),
                            i - len - 1,
                        ));
                    }
                    return Err(PyErr::NotPorted(format!(
                        "a replacement naming a group {} (a non-ASCII identifier)",
                        repr_str(&name)
                    )));
                }
                match p.names.get(&name) {
                    Some(g) => *g,
                    None => return Err(crash("IndexError", format!("unknown group name {}", repr_str(&name)))),
                }
            };
            addgroup(&mut out, index, i - len - 1)?;
        } else if c == '0' {
            let mut v = 0u32;
            for _ in 0..2 {
                match peek(i) {
                    Some(d @ '0'..='7') => {
                        v = v * 8 + (d as u32 - '0' as u32);
                        i += 1;
                    }
                    _ => break,
                }
            }
            out.push(char::from_u32(v & 0xff).unwrap());
        } else if c.is_ascii_digit() {
            let mut digits = c.to_string();
            let mut octal = false;
            if let Some(d) = peek(i).filter(char::is_ascii_digit) {
                digits.push(d);
                i += 1;
                if c < '8' && d < '8' && peek(i).is_some_and(|e| ('0'..='7').contains(&e)) {
                    digits.push(peek(i).unwrap());
                    i += 1;
                    octal = true;
                    let v = u32::from_str_radix(&digits, 8).unwrap();
                    if v > 0o377 {
                        return Err(template_error(
                            &s,
                            &format!("octal escape value \\{digits} outside of range 0-0o377"),
                            i - 4,
                        ));
                    }
                    out.push(char::from_u32(v).unwrap());
                }
            }
            if !octal {
                addgroup(&mut out, digits.parse().unwrap(), i - digits.len())?;
            }
        } else {
            match c {
                'a' => out.push('\x07'),
                'b' => out.push('\x08'),
                'f' => out.push('\x0c'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'v' => out.push('\x0b'),
                '\\' => out.push('\\'),
                c if c.is_ascii_alphabetic() => {
                    return Err(template_error(&s, &format!("bad escape \\{c}"), i - 2));
                }
                c => {
                    out.push('\\');
                    out.push(c);
                }
            }
        }
    }
    Ok(out)
}

fn ascii_identifier(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A character as a Rust regex literal.
fn lit(c: u32) -> Result<String, Fail> {
    match char::from_u32(c) {
        Some(ch) => Ok(format!("\\x{{{:x}}}", ch as u32)),
        None => Err(Fail::Unknown("a pattern with a surrogate code point".into())),
    }
}

#[derive(Clone, Debug)]
enum Item {
    Lit(u32),
    Range(u32, u32),
    /// a Rust class for a category (`\d`, ...)
    Class(String),
}

struct P {
    s: Vec<char>,
    i: usize,
    flags: u32,
    /// groups opened so far + 1 (`state.groups`)
    groups: usize,
    /// groups not yet closed
    open: Vec<usize>,
    names: HashMap<String, usize>,
    untranslatable: Option<String>,
    dollar: bool,
    unicode_boundary: bool,
    depth: usize,
}

impl P {
    /// The next token (`Tokenizer.next`): a character, or a backslash and the one after it.
    fn next_tok(&self) -> Result<Option<String>, Fail> {
        let Some(&c) = self.s.get(self.i) else { return Ok(None) };
        if c == '\\' {
            return match self.s.get(self.i + 1) {
                Some(&d) => Ok(Some(format!("\\{d}"))),
                None => Err(Fail::Invalid),
            };
        }
        Ok(Some(c.to_string()))
    }

    fn get(&mut self) -> Result<Option<String>, Fail> {
        let t = self.next_tok()?;
        if let Some(t) = &t {
            self.i += t.chars().count();
        }
        Ok(t)
    }

    fn matches(&mut self, c: char) -> Result<bool, Fail> {
        if self.next_tok()?.as_deref() == Some(c.encode_utf8(&mut [0; 4])) {
            self.i += 1;
            return Ok(true);
        }
        Ok(false)
    }

    fn next_is(&self, set: impl Fn(char) -> bool) -> bool {
        // a backslash token is never in a plain character set
        self.s.get(self.i).is_some_and(|c| *c != '\\' && set(*c))
    }

    fn untranslatable(&mut self, why: &str) {
        self.untranslatable.get_or_insert_with(|| why.to_string());
    }

    fn ascii(&self, flags: u32) -> bool {
        flags & F_A != 0
    }

    fn category(&mut self, c: char, flags: u32) -> Option<String> {
        let ascii = self.ascii(flags);
        Some(
            match c {
                'd' if ascii => "[0-9]",
                'D' if ascii => "[^0-9]",
                's' if ascii => r"[ \t\n\r\x0b\x0c]",
                'S' if ascii => r"[^ \t\n\r\x0b\x0c]",
                'w' if ascii => "[0-9A-Za-z_]",
                'W' if ascii => "[^0-9A-Za-z_]",
                'd' => r"\p{Nd}",
                'D' => r"\P{Nd}",
                's' => SPACE,
                'S' => NOT_SPACE,
                'w' => WORD,
                'W' => NOT_WORD,
                _ => return None,
            }
            .to_string(),
        )
    }

    /// `_class_escape` / `_escape`'s shared literal escapes: Some(code), None (not one of them).
    fn literal_escape(&mut self, c: char, in_class: bool) -> Result<Option<u32>, Fail> {
        let hex = |p: &mut P, n: usize| -> Result<u32, Fail> {
            let mut v = String::new();
            while v.len() < n && p.next_is(|c| c.is_ascii_hexdigit()) {
                v.push(p.s[p.i]);
                p.i += 1;
            }
            if v.len() != n {
                return Err(Fail::Invalid);
            }
            Ok(u32::from_str_radix(&v, 16).unwrap())
        };
        Ok(Some(match c {
            'a' => 7,
            'b' if in_class => 8,
            'f' => 12,
            'n' => 10,
            'r' => 13,
            't' => 9,
            'v' => 11,
            '\\' => '\\' as u32,
            'x' => hex(self, 2)?,
            'u' => hex(self, 4)?,
            'U' => {
                let v = hex(self, 8)?;
                if v > 0x10FFFF {
                    return Err(Fail::Invalid);
                }
                v
            }
            'N' => return Err(Fail::Unknown(r"a pattern with a \N{...} character name".into())),
            _ => return Ok(None),
        }))
    }

    fn class_escape(&mut self, c: char, flags: u32) -> Result<Item, Fail> {
        if let Some(cls) = self.category(c, flags) {
            return Ok(Item::Class(cls));
        }
        if let Some(v) = self.literal_escape(c, true)? {
            return Ok(Item::Lit(v));
        }
        if c.is_digit(8) {
            let mut v = c as u32 - '0' as u32;
            for _ in 0..2 {
                if self.next_is(|c| c.is_digit(8)) {
                    v = v * 8 + (self.s[self.i] as u32 - '0' as u32);
                    self.i += 1;
                } else {
                    break;
                }
            }
            if v > 0o377 {
                return Err(Fail::Invalid);
            }
            return Ok(Item::Lit(v));
        }
        if c.is_ascii_alphanumeric() {
            return Err(Fail::Invalid);
        }
        Ok(Item::Lit(c as u32))
    }

    fn parse(&mut self) -> Result<String, Fail> {
        let body = self.parse_sub(self.flags & F_X != 0, 0)?;
        if self.next_tok()?.is_some() {
            return Err(Fail::Invalid); // unbalanced parenthesis
        }
        Ok(body)
    }

    fn parse_sub(&mut self, mut verbose: bool, nested: usize) -> Result<String, Fail> {
        self.depth += 1;
        if self.depth > 50 {
            return Err(Fail::Unknown("a pattern nested deeper than 50 groups".into()));
        }
        let mut items = Vec::new();
        let flags = self.flags;
        loop {
            let first = nested == 0 && items.is_empty();
            items.push(self.parse_seq(verbose, nested + 1, first, flags)?);
            if !self.matches('|')? {
                break;
            }
            if nested == 0 {
                verbose = self.flags & F_X != 0;
            }
        }
        self.depth -= 1;
        Ok(items.join("|"))
    }

    /// `_parse`: one alternative. `flags`: the flags in force (global and scoped).
    fn parse_seq(&mut self, verbose: bool, nested: usize, first: bool, flags: u32) -> Result<String, Fail> {
        let mut verbose = verbose;
        let mut flags = flags;
        // each item: (rust text, kind) where kind tells what a repeat may follow
        let mut out: Vec<(String, Kind)> = Vec::new();
        while let Some(this) = self.next_tok()? {
            if this == "|" || this == ")" {
                break;
            }
            self.get()?;
            let c0 = this.chars().next().unwrap();
            if verbose {
                if " \t\n\r\x0b\x0c".contains(c0) && this.len() == 1 {
                    continue;
                }
                if this == "#" {
                    loop {
                        match self.get()? {
                            None => break,
                            Some(t) if t == "\n" => break,
                            _ => {}
                        }
                    }
                    continue;
                }
            }
            if c0 == '\\' {
                let c = this.chars().nth(1).unwrap();
                out.push(self.escape(c, flags)?);
            } else if !".\\[{()*+?^$|".contains(c0) {
                out.push((lit(c0 as u32)?, Kind::Unit));
            } else if c0 == '[' {
                out.push((self.class(flags)?, Kind::Unit));
            } else if "*+?{".contains(c0) {
                let here = self.i;
                let (min, max): (u64, Option<u64>) = match c0 {
                    '?' => (0, Some(1)),
                    '*' => (0, None),
                    '+' => (1, None),
                    _ => {
                        if self.next_is(|c| c == '}') {
                            out.push((lit('{' as u32)?, Kind::Unit));
                            continue;
                        }
                        let mut lo = String::new();
                        let mut hi = String::new();
                        while self.next_is(|c| c.is_ascii_digit()) {
                            lo.push(self.s[self.i]);
                            self.i += 1;
                        }
                        let comma = self.matches(',')?;
                        if comma {
                            while self.next_is(|c| c.is_ascii_digit()) {
                                hi.push(self.s[self.i]);
                                self.i += 1;
                            }
                        } else {
                            hi = lo.clone();
                        }
                        if !self.matches('}')? {
                            out.push((lit('{' as u32)?, Kind::Unit));
                            self.i = here;
                            continue;
                        }
                        let big = |d: &str| {
                            d.trim_start_matches('0').len() > 10 || d.parse::<u64>().unwrap_or(0) >= MAXREPEAT
                        };
                        let mut min = 0;
                        let mut max = None;
                        if !lo.is_empty() {
                            if big(&lo) {
                                return Err(Fail::Crash("OverflowError: the repetition number is too large".into()));
                            }
                            min = lo.parse().unwrap();
                        }
                        if !hi.is_empty() {
                            if big(&hi) {
                                return Err(Fail::Crash("OverflowError: the repetition number is too large".into()));
                            }
                            let m: u64 = hi.parse().unwrap();
                            if m < min {
                                return Err(Fail::Invalid);
                            }
                            max = Some(m);
                        }
                        (min, max)
                    }
                };
                let Some((atom, kind)) = out.pop() else {
                    return Err(Fail::Invalid); // nothing to repeat
                };
                match kind {
                    Kind::At => return Err(Fail::Invalid),
                    Kind::Repeat => return Err(Fail::Invalid), // multiple repeat
                    _ => {}
                }
                let q = match (min, max) {
                    (0, Some(1)) => "?".to_string(),
                    (0, None) => "*".to_string(),
                    (1, None) => "+".to_string(),
                    (m, None) => format!("{{{m},}}"),
                    (m, Some(n)) if m == n => format!("{{{m}}}"),
                    (m, Some(n)) => format!("{{{m},{n}}}"),
                };
                let lazy = if self.matches('?')? {
                    "?"
                } else {
                    if self.matches('+')? {
                        self.untranslatable("a possessive repeat");
                    }
                    ""
                };
                out.push((format!("(?:{atom}){q}{lazy}"), Kind::Repeat));
            } else if c0 == '.' {
                let dot = if flags & F_S != 0 { "(?s:.)" } else { "." };
                out.push((dot.into(), Kind::Unit));
            } else if c0 == '(' {
                match self.group(verbose, nested, first && out.is_empty(), flags)? {
                    Group::Item(t) => out.push((t, Kind::Group)),
                    Group::Placeholder => out.push((String::new(), Kind::Unit)),
                    Group::Nothing => {}
                    Group::Global => {
                        verbose = self.flags & F_X != 0;
                        flags |= self.flags;
                    }
                }
            } else if c0 == '^' {
                let t = if flags & F_M != 0 { "(?m:^)" } else { r"\A" };
                out.push((t.into(), Kind::At));
            } else if c0 == '$' {
                let t = if flags & F_M != 0 {
                    "(?m:$)"
                } else {
                    self.dollar = true;
                    r"\z"
                };
                out.push((t.into(), Kind::At));
            }
        }
        Ok(out.into_iter().map(|(t, _)| t).collect())
    }

    fn escape(&mut self, c: char, flags: u32) -> Result<(String, Kind), Fail> {
        match c {
            'A' => return Ok((r"\A".into(), Kind::At)),
            'z' | 'Z' => return Ok((r"\z".into(), Kind::At)),
            'b' | 'B' => {
                let ascii = self.ascii(flags);
                if !ascii {
                    self.unicode_boundary = true;
                }
                let t = match (c, ascii) {
                    ('b', true) => r"(?-u:\b)",
                    ('B', true) => r"(?-u:\B)",
                    ('b', false) => r"\b",
                    _ => r"\B",
                };
                return Ok((t.into(), Kind::At));
            }
            _ => {}
        }
        if let Some(cls) = self.category(c, flags) {
            return Ok((cls, Kind::Unit));
        }
        if let Some(v) = self.literal_escape(c, false)? {
            return Ok((lit(v)?, Kind::Unit));
        }
        if c == '0' {
            let mut v = 0;
            for _ in 0..2 {
                if self.next_is(|c| c.is_digit(8)) {
                    v = v * 8 + (self.s[self.i] as u32 - '0' as u32);
                    self.i += 1;
                } else {
                    break;
                }
            }
            return Ok((lit(v)?, Kind::Unit));
        }
        if c.is_ascii_digit() {
            let mut digits = c.to_string();
            if self.next_is(|c| c.is_ascii_digit()) {
                let d = self.s[self.i];
                digits.push(d);
                self.i += 1;
                if c < '8' && d < '8' && self.next_is(|c| c.is_digit(8)) {
                    digits.push(self.s[self.i]);
                    self.i += 1;
                    let v = u32::from_str_radix(&digits, 8).unwrap();
                    if v > 0o377 {
                        return Err(Fail::Invalid);
                    }
                    return Ok((lit(v)?, Kind::Unit));
                }
            }
            let group: usize = digits.parse().unwrap();
            if group < self.groups {
                if self.open.contains(&group) {
                    return Err(Fail::Invalid); // cannot refer to an open group
                }
                self.untranslatable("a backreference");
                return Ok((String::new(), Kind::Unit));
            }
            return Err(Fail::Invalid);
        }
        if c.is_ascii_alphabetic() {
            return Err(Fail::Invalid);
        }
        Ok((lit(c as u32)?, Kind::Unit))
    }

    fn class(&mut self, flags: u32) -> Result<String, Fail> {
        let negate = self.matches('^')?;
        let mut set: Vec<Item> = Vec::new();
        loop {
            let Some(this) = self.get()? else {
                return Err(Fail::Invalid); // unterminated character set
            };
            if this == "]" && !set.is_empty() {
                break;
            }
            let code1 = if let Some(c) = this.strip_prefix('\\') {
                self.class_escape(c.chars().next().unwrap(), flags)?
            } else {
                Item::Lit(this.chars().next().unwrap() as u32)
            };
            if self.matches('-')? {
                let Some(that) = self.get()? else {
                    return Err(Fail::Invalid);
                };
                if that == "]" {
                    set.push(code1);
                    set.push(Item::Lit('-' as u32));
                    break;
                }
                let code2 = if let Some(c) = that.strip_prefix('\\') {
                    self.class_escape(c.chars().next().unwrap(), flags)?
                } else {
                    Item::Lit(that.chars().next().unwrap() as u32)
                };
                let (Item::Lit(lo), Item::Lit(hi)) = (code1, code2) else {
                    return Err(Fail::Invalid); // bad character range
                };
                if hi < lo {
                    return Err(Fail::Invalid);
                }
                set.push(Item::Range(lo, hi));
            } else {
                set.push(code1);
            }
        }
        let mut body = String::new();
        for it in &set {
            match it {
                Item::Lit(c) => body.push_str(&lit(*c)?),
                Item::Range(a, b) => {
                    body.push_str(&lit(*a)?);
                    body.push('-');
                    body.push_str(&lit(*b)?);
                }
                Item::Class(c) => body.push_str(c),
            }
        }
        Ok(format!("[{}{body}]", if negate { "^" } else { "" }))
    }

    fn group_name(&mut self, terminator: char) -> Result<String, Fail> {
        let mut name = String::new();
        loop {
            let Some(c) = self.get()? else {
                return Err(Fail::Invalid);
            };
            if c == terminator.to_string() {
                if name.is_empty() {
                    return Err(Fail::Invalid);
                }
                break;
            }
            name.push_str(&c);
        }
        if !ascii_identifier(&name) {
            if name.is_ascii() {
                return Err(Fail::Invalid);
            }
            return Err(Fail::Unknown("a pattern with a non-ASCII group name".into()));
        }
        Ok(name)
    }

    fn group(&mut self, verbose: bool, nested: usize, first: bool, flags: u32) -> Result<Group, Fail> {
        let mut capture = true;
        let mut name = None;
        let mut add = 0u32;
        let mut del = 0u32;
        if self.matches('?')? {
            let Some(ch) = self.get()? else {
                return Err(Fail::Invalid);
            };
            let c = ch.chars().next().unwrap();
            if ch.len() > 1 {
                return Err(Fail::Invalid); // unknown extension ?\x
            }
            match c {
                'P' => {
                    if self.matches('<')? {
                        name = Some(self.group_name('>')?);
                    } else if self.matches('=')? {
                        let n = self.group_name(')')?;
                        let Some(&g) = self.names.get(&n) else {
                            return Err(Fail::Invalid);
                        };
                        if self.open.contains(&g) {
                            return Err(Fail::Invalid);
                        }
                        self.untranslatable("a backreference");
                        return Ok(Group::Placeholder);
                    } else {
                        return Err(Fail::Invalid);
                    }
                }
                ':' => capture = false,
                '#' => {
                    loop {
                        match self.get()? {
                            None => return Err(Fail::Invalid),
                            Some(t) if t == ")" => break,
                            _ => {}
                        }
                    }
                    return Ok(Group::Nothing);
                }
                '=' | '!' | '<' => {
                    if c == '<' {
                        match self.get()?.as_deref() {
                            Some("=") | Some("!") => {}
                            _ => return Err(Fail::Invalid),
                        }
                        self.untranslatable("a lookbehind");
                        // whether it is fixed-width is decided when Python compiles it
                        self.parse_sub(verbose, nested + 1)?;
                        if !self.matches(')')? {
                            return Err(Fail::Invalid);
                        }
                        return Err(Fail::Unknown("a pattern with a lookbehind".into()));
                    }
                    self.untranslatable("a lookahead");
                    self.parse_sub(verbose, nested + 1)?;
                    if !self.matches(')')? {
                        return Err(Fail::Invalid);
                    }
                    return Ok(Group::Placeholder);
                }
                '(' => return Err(Fail::Unknown("a pattern with a conditional group".into())),
                '>' => {
                    capture = false;
                    self.untranslatable("an atomic group");
                }
                c if flag(c).is_some() || c == '-' => {
                    match self.parse_flags(c)? {
                        None => {
                            if !first {
                                return Err(Fail::Invalid); // global flags not at the start
                            }
                            return Ok(Group::Global);
                        }
                        Some((a, d)) => {
                            add = a;
                            del = d;
                            capture = false;
                        }
                    }
                }
                _ => return Err(Fail::Invalid),
            }
        }
        let gid = if capture {
            let gid = self.groups;
            self.groups += 1;
            if self.groups > MAXGROUPS {
                return Err(Fail::Invalid);
            }
            if let Some(n) = &name {
                if self.names.contains_key(n) {
                    return Err(Fail::Invalid); // redefinition of group name
                }
                self.names.insert(n.clone(), gid);
            }
            self.open.push(gid);
            Some(gid)
        } else {
            None
        };
        let sub_verbose = (verbose || add & F_X != 0) && del & F_X == 0;
        let inner_flags = (flags | add) & !del;
        let saved = self.flags;
        self.flags = inner_flags;
        let body = self.parse_sub(sub_verbose, nested + 1)?;
        self.flags = saved;
        if !self.matches(')')? {
            return Err(Fail::Invalid);
        }
        if let Some(g) = gid {
            self.open.retain(|x| *x != g);
        }
        let case = |f: u32| -> String {
            match (add & f != 0, del & f != 0) {
                (true, _) => "i".into(),
                (_, true) => "-i".into(),
                _ => String::new(),
            }
        };
        let ci = if F_I & (add | del) != 0 {
            case(F_I)
        } else {
            String::new()
        };
        let inner = if ci.is_empty() { body } else { format!("(?{ci}:{body})") };
        Ok(Group::Item(if gid.is_some() {
            format!("({inner})")
        } else {
            format!("(?:{inner})")
        }))
    }

    /// `_parse_flags`: None for global flags (`(?i)`), else (add, del).
    fn parse_flags(&mut self, mut c: char) -> Result<Option<(u32, u32)>, Fail> {
        let mut add = 0u32;
        let mut del = 0u32;
        const TYPE: u32 = F_A | F_L | F_U;
        if c != '-' {
            loop {
                let f = flag(c).ok_or(Fail::Invalid)?;
                if c == 'L' {
                    return Err(Fail::Invalid);
                }
                add |= f;
                if f & TYPE != 0 && add & TYPE != f {
                    return Err(Fail::Invalid);
                }
                let Some(t) = self.get()? else {
                    return Err(Fail::Invalid);
                };
                c = t.chars().next().unwrap();
                if t.len() > 1 {
                    return Err(Fail::Invalid);
                }
                if ")-:".contains(c) {
                    break;
                }
                if flag(c).is_none() {
                    return Err(Fail::Invalid);
                }
            }
        }
        if c == ')' {
            self.flags |= add;
            return Ok(None);
        }
        if c == '-' {
            let Some(t) = self.get()? else {
                return Err(Fail::Invalid);
            };
            c = t.chars().next().unwrap();
            if t.len() > 1 || flag(c).is_none() {
                return Err(Fail::Invalid);
            }
            loop {
                let f = flag(c).unwrap();
                if f & TYPE != 0 {
                    return Err(Fail::Invalid);
                }
                del |= f;
                let Some(t) = self.get()? else {
                    return Err(Fail::Invalid);
                };
                c = t.chars().next().unwrap();
                if t.len() > 1 {
                    return Err(Fail::Invalid);
                }
                if c == ':' {
                    break;
                }
                if flag(c).is_none() {
                    return Err(Fail::Invalid);
                }
            }
        }
        if add & del != 0 {
            return Err(Fail::Invalid);
        }
        Ok(Some((add, del)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// a character or class
    Unit,
    /// a group
    Group,
    /// an anchor (nothing to repeat)
    At,
    /// a repeat (a second one is "multiple repeat")
    Repeat,
}

enum Group {
    Item(String),
    /// a lookahead or backreference (untranslatable): an item a repeat may follow
    Placeholder,
    /// a comment
    Nothing,
    /// global flags at the start
    Global,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid(p: &str) -> bool {
        matches!(compile(p), Ok(Compiled::Ok(_)))
    }

    fn groups(p: &str, s: &str) -> Option<Vec<Option<String>>> {
        let Ok(Compiled::Ok(Ok(pat))) = compile(p) else {
            panic!("{p} does not translate")
        };
        fullmatch(&pat, s).unwrap()
    }

    #[test]
    fn validity_is_pythons() {
        for p in [
            "a",
            "(.*)",
            "a{",
            "a{,3}",
            "x{a}",
            "[]a]",
            "[a-]",
            r"\.",
            r"\d+_total",
            "(?i)abc",
            "(?P<n>x)",
            "(?:a*)*",
            "a{2}?",
            "(?i:a)b",
            r"[\w.-]",
            "a|",
            "",
            "{}",
        ] {
            assert!(valid(p), "{p} should be valid");
        }
        for p in [
            "*a",
            "a**",
            "(",
            ")",
            "[a",
            r"\q",
            r"\",
            "[z-a]",
            "a{3,2}",
            "(?P<1>x)",
            "(?P<a>x)(?P<a>y)",
            "a(?i)",
            r"\2(a)",
            "(?x",
            r"[\d-z]",
        ] {
            assert!(matches!(compile(p), Ok(Compiled::Invalid)), "{p} should be invalid");
        }
        assert!(compile("a{99999999999}").is_err());
        assert!(matches!(compile("(?=a)"), Ok(Compiled::Ok(Err(_)))));
        assert!(matches!(compile(r"(a)\1"), Ok(Compiled::Ok(Err(_)))));
    }

    #[test]
    fn matching_and_expansion_are_pythons() {
        assert_eq!(
            groups("(.*)_seconds", "http_seconds"),
            Some(vec![Some("http_seconds".into()), Some("http".into())])
        );
        assert_eq!(groups("a|ab", "ab").map(|g| g.len()), Some(1));
        assert_eq!(groups(r"(?i)HTTP_(\w+)", "http_x").unwrap()[1].as_deref(), Some("x"));
        let Ok(Compiled::Ok(Ok(p))) = compile("(a)(b)?") else {
            panic!()
        };
        let g = fullmatch(&p, "a").unwrap().unwrap();
        assert_eq!(expand(&p, &g, r"\1-\2x\.$x").unwrap(), r"a-x\.$x");
        assert_eq!(
            expand(&p, &g, r"\3"),
            Err(crash("PatternError", "invalid group reference 3 at position 1"))
        );
        assert_eq!(
            expand(&p, &g, r"\q"),
            Err(crash("PatternError", r"bad escape \q at position 0"))
        );
        assert_eq!(
            expand(&p, &g, r"\g<x>"),
            Err(crash("IndexError", "unknown group name 'x'"))
        );
        assert_eq!(
            expand(&p, &g, r"\g<1a>"),
            Err(crash("PatternError", "bad character in group name '1a' at position 3"))
        );
    }
}
