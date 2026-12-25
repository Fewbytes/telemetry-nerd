//! What `catalog/context.py` reads from Python source with `ast.parse` and `ast.walk`: every call
//! in breadth-first order (the order `ast.walk` yields them), with its function name, arguments
//! and line, and the module-level string constants.
//!
//! A parser for Python 3 source that builds only the tree shape `ast.walk` traverses: every node
//! that can hold a call, with its children in `_fields` order (leaves that never hold one, such
//! as contexts, operators and unannotated `arg`s, are left out: that keeps the breadth-first order
//! of the rest). It is strict: what it does not read with certainty (an unusual construct, or
//! source that is not valid Python, whose SyntaxError text it cannot reproduce) is an error, and
//! the caller refuses the file rather than answering differently from the Python daemon.

use std::collections::{HashMap, VecDeque};

#[derive(Clone, Debug)]
pub struct Node {
    pub k: K,
    pub line: usize,
    pub kids: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum K {
    Module,
    /// a call: kids are [func, args..., keywords...]
    Call {
        nargs: usize,
    },
    /// `name=value` (None: `**value`); kids [value]
    Keyword(Option<String>),
    Name(String),
    /// kids [value]
    Attribute(String),
    /// a `str` constant
    Str(String),
    /// an int, float or bool constant, as `float()` reads it
    Num(f64),
    /// any other constant (None, bytes, complex, Ellipsis), and f-strings (JoinedStr)
    Const,
    List,
    Tuple,
    Starred,
    Subscript,
    /// kids [targets..., value]
    Assign {
        ntargets: usize,
    },
    Other,
}

impl Node {
    fn new(k: K, line: usize, kids: Vec<Node>) -> Node {
        Node { k, line, kids }
    }

    /// A call's positional arguments (Starred included).
    pub fn args(&self) -> &[Node] {
        match self.k {
            K::Call { nargs } => &self.kids[1..1 + nargs],
            _ => &[],
        }
    }

    /// A call's keywords.
    pub fn keywords(&self) -> &[Node] {
        match self.k {
            K::Call { nargs } => &self.kids[1 + nargs..],
            _ => &[],
        }
    }
}

/// The source was not read; `line` is where the reader stopped.
#[derive(Debug)]
pub struct Unread {
    pub line: usize,
}

type R<T> = Result<T, Unread>;

/// Every node of the tree in `ast.walk` order (breadth first).
pub fn walk(tree: &Node) -> Vec<&Node> {
    let mut out = Vec::new();
    let mut todo: VecDeque<&Node> = VecDeque::from([tree]);
    while let Some(n) = todo.pop_front() {
        todo.extend(n.kids.iter());
        out.push(n);
    }
    out
}

/// `_module_strings`: module-level `NAME = "literal"` assignments (the last one wins).
pub fn module_strings(tree: &Node) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for stmt in &tree.kids {
        if let K::Assign { ntargets: 1 } = stmt.k
            && let (K::Name(id), K::Str(v)) = (&stmt.kids[0].k, &stmt.kids[1].k)
        {
            out.insert(id.clone(), v.clone());
        }
    }
    out
}

/// `ast.parse(text)`, as far as this reads it.
pub fn parse(text: &str) -> R<Node> {
    if text.contains('\0') {
        return Err(Unread { line: 1 });
    }
    let text = text.replace("\r\n", "\n");
    if text.contains('\r') {
        return Err(Unread { line: 1 });
    }
    let toks = tokenize(&text)?;
    let mut p = Parser { toks, i: 0 };
    let mut body = Vec::new();
    while !p.at(&T::End) {
        p.statement(&mut body)?;
    }
    Ok(Node::new(K::Module, 1, body))
}

// tokens -------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum T {
    Name(String),
    /// None: a complex literal
    Num(Option<f64>),
    /// (kind, decoded value of a plain str)
    Str(SKind, Option<String>),
    Op(&'static str),
    Newline,
    Indent,
    Dedent,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum SKind {
    Str,
    Bytes,
    F,
}

#[derive(Clone, Debug)]
struct Tok {
    t: T,
    line: usize,
}

const OPS: [&str; 49] = [
    "**=", "//=", ">>=", "<<=", "...", "->", ":=", "==", "!=", "<=", ">=", "**", "//", "<<", ">>", "+=", "-=", "*=",
    "/=", "%=", "&=", "|=", "^=", "@=", "+", "-", "*", "/", "%", "@", "&", "|", "^", "~", "<", ">", "(", ")", "[", "]",
    "{", "}", ",", ":", ";", ".", "=", "<>", "!",
];

const KEYWORDS: [&str; 35] = [
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
    "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "nonlocal",
    "not", "or", "pass", "raise", "return", "try", "while", "with", "yield",
];

fn is_kw(s: &str) -> bool {
    KEYWORDS.contains(&s)
}

fn ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

struct Lexer<'a> {
    s: &'a [char],
    i: usize,
    line: usize,
}

impl Lexer<'_> {
    fn peek(&self, k: usize) -> Option<char> {
        self.s.get(self.i + k).copied()
    }
    fn err<X>(&self) -> R<X> {
        Err(Unread { line: self.line })
    }
}

fn tokenize(text: &str) -> R<Vec<Tok>> {
    let chars: Vec<char> = text.chars().collect();
    let mut lx = Lexer {
        s: &chars,
        i: 0,
        line: 1,
    };
    let mut out: Vec<Tok> = Vec::new();
    let mut indents: Vec<(usize, usize)> = vec![(0, 0)];
    let mut depth = 0usize;
    let mut at_line_start = true;
    let mut pending = false; // tokens since the last NEWLINE
    loop {
        if at_line_start && depth == 0 {
            // the indentation of a logical line (tab: next multiple of 8; and of 1, to catch an
            // inconsistent mix, Python's TabError)
            let (mut col, mut alt) = (0usize, 0usize);
            loop {
                match lx.peek(0) {
                    Some(' ') => {
                        col += 1;
                        alt += 1;
                    }
                    Some('\t') => {
                        col = (col / 8 + 1) * 8;
                        alt += 1;
                    }
                    Some('\x0c') => {
                        col = 0;
                        alt = 0;
                    }
                    _ => break,
                }
                lx.i += 1;
            }
            match lx.peek(0) {
                None => break,
                Some('#') => {
                    while lx.peek(0).is_some_and(|c| c != '\n') {
                        lx.i += 1;
                    }
                    continue;
                }
                Some('\n') => {
                    lx.i += 1;
                    lx.line += 1;
                    continue;
                }
                Some('\\') => return lx.err(),
                _ => {}
            }
            let (top, talt) = *indents.last().unwrap();
            if col > top {
                if alt <= talt {
                    return lx.err();
                }
                indents.push((col, alt));
                out.push(Tok {
                    t: T::Indent,
                    line: lx.line,
                });
            } else {
                while col < indents.last().unwrap().0 {
                    indents.pop();
                    out.push(Tok {
                        t: T::Dedent,
                        line: lx.line,
                    });
                }
                if indents.last().unwrap() != &(col, alt) {
                    return lx.err();
                }
            }
            at_line_start = false;
        }
        let Some(c) = lx.peek(0) else { break };
        match c {
            ' ' | '\t' | '\x0c' => lx.i += 1,
            '#' => {
                while lx.peek(0).is_some_and(|c| c != '\n') {
                    lx.i += 1;
                }
            }
            '\n' => {
                lx.i += 1;
                if depth == 0 {
                    if pending {
                        out.push(Tok {
                            t: T::Newline,
                            line: lx.line,
                        });
                        pending = false;
                    }
                    at_line_start = true;
                }
                lx.line += 1;
            }
            '\\' => {
                if lx.peek(1) != Some('\n') {
                    return lx.err();
                }
                lx.i += 2;
                lx.line += 1;
                if lx.peek(0).is_none() {
                    return lx.err();
                }
            }
            _ => {
                let line = lx.line;
                let t = token(&mut lx, &mut depth)?;
                pending = true;
                out.push(Tok { t, line });
            }
        }
    }
    if depth > 0 {
        return lx.err();
    }
    if pending {
        out.push(Tok {
            t: T::Newline,
            line: lx.line,
        });
    }
    while indents.len() > 1 {
        indents.pop();
        out.push(Tok {
            t: T::Dedent,
            line: lx.line,
        });
    }
    out.push(Tok {
        t: T::End,
        line: lx.line,
    });
    Ok(out)
}

fn token(lx: &mut Lexer, depth: &mut usize) -> R<T> {
    let c = lx.peek(0).unwrap();
    if ident_start(c) {
        let start = lx.i;
        while lx.peek(0).is_some_and(ident_char) {
            lx.i += 1;
        }
        let word: String = lx.s[start..lx.i].iter().collect();
        if matches!(lx.peek(0), Some('\'' | '"')) {
            let p = word.to_ascii_lowercase();
            let kind = match p.as_str() {
                "r" | "u" => Some((SKind::Str, p == "r")),
                "b" | "br" | "rb" => Some((SKind::Bytes, p.contains('r'))),
                "f" | "fr" | "rf" => Some((SKind::F, p.contains('r'))),
                _ => None,
            };
            return match kind {
                Some((kind, raw)) => string(lx, kind, raw),
                None => lx.err(), // t-strings, unknown prefixes
            };
        }
        if lx.peek(0).is_some_and(|c| !c.is_ascii()) {
            return lx.err(); // a non-ASCII identifier: not read here
        }
        return Ok(T::Name(word));
    }
    if !c.is_ascii() {
        return lx.err();
    }
    if c.is_ascii_digit() || (c == '.' && lx.peek(1).is_some_and(|d| d.is_ascii_digit())) {
        return number(lx);
    }
    if c == '\'' || c == '"' {
        return string(lx, SKind::Str, false);
    }
    for op in OPS {
        let n = op.len();
        if op.chars().enumerate().all(|(k, oc)| lx.peek(k) == Some(oc)) {
            if op == "<>" || op == "!" {
                return lx.err();
            }
            lx.i += n;
            match op {
                "(" | "[" | "{" => *depth += 1,
                ")" | "]" | "}" => {
                    if *depth == 0 {
                        return lx.err();
                    }
                    *depth -= 1;
                }
                _ => {}
            }
            return Ok(T::Op(op));
        }
    }
    lx.err()
}

/// digitpart: digit (_? digit)*; false when there is none.
fn digits(lx: &mut Lexer, ok: impl Fn(char) -> bool, buf: &mut String) -> bool {
    if !lx.peek(0).is_some_and(&ok) {
        return false;
    }
    loop {
        match lx.peek(0) {
            Some(c) if ok(c) => {
                buf.push(c);
                lx.i += 1;
            }
            Some('_') if lx.peek(1).is_some_and(&ok) => lx.i += 1,
            _ => break,
        }
    }
    true
}

fn number(lx: &mut Lexer) -> R<T> {
    let mut buf = String::new();
    let mut value: Option<f64>;
    let radix = match (lx.peek(0), lx.peek(1).map(|c| c.to_ascii_lowercase())) {
        (Some('0'), Some('x')) => 16,
        (Some('0'), Some('o')) => 8,
        (Some('0'), Some('b')) => 2,
        _ => 10,
    };
    if radix != 10 {
        lx.i += 2;
        if lx.peek(0) == Some('_') {
            lx.i += 1;
        }
        if !digits(lx, |c| c.is_digit(radix), &mut buf) {
            return lx.err();
        }
        value = u128::from_str_radix(&buf, radix).ok().map(|v| v as f64);
        if value.is_none() {
            return lx.err();
        }
    } else {
        let mut is_float = false;
        let int_part = digits(lx, |c| c.is_ascii_digit(), &mut buf);
        if lx.peek(0) == Some('.') {
            is_float = true;
            buf.push('.');
            lx.i += 1;
            let frac = digits(lx, |c| c.is_ascii_digit(), &mut buf);
            if !int_part && !frac {
                return lx.err();
            }
        }
        if matches!(lx.peek(0), Some('e' | 'E')) {
            is_float = true;
            buf.push('e');
            lx.i += 1;
            if let Some(s @ ('+' | '-')) = lx.peek(0) {
                buf.push(s);
                lx.i += 1;
            }
            if !digits(lx, |c| c.is_ascii_digit(), &mut buf) {
                return lx.err();
            }
        }
        if !is_float && buf.len() > 1 && buf.starts_with('0') && buf.chars().any(|c| c != '0') {
            return lx.err(); // leading zeros
        }
        value = buf.parse::<f64>().ok();
        if value.is_some_and(f64::is_infinite) {
            return lx.err();
        }
    }
    if matches!(lx.peek(0), Some('j' | 'J')) {
        lx.i += 1;
        value = None; // complex: not an int or float
    }
    if lx.peek(0).is_some_and(|c| ident_char(c) || !c.is_ascii() || c == '.') {
        return lx.err();
    }
    Ok(T::Num(value))
}

/// A string literal from its opening quote; a plain `str` is decoded.
fn string(lx: &mut Lexer, kind: SKind, raw: bool) -> R<T> {
    let q = lx.peek(0).unwrap();
    let triple = lx.peek(1) == Some(q) && lx.peek(2) == Some(q);
    lx.i += if triple { 3 } else { 1 };
    let mut val = String::new();
    loop {
        let Some(c) = lx.peek(0) else { return lx.err() };
        if c == q && (!triple || (lx.peek(1) == Some(q) && lx.peek(2) == Some(q))) {
            lx.i += if triple { 3 } else { 1 };
            break;
        }
        match c {
            '\n' => {
                if !triple {
                    return lx.err();
                }
                val.push('\n');
                lx.line += 1;
                lx.i += 1;
            }
            '\\' => {
                let Some(n) = lx.peek(1) else { return lx.err() };
                if kind == SKind::F && matches!(n, '{' | '}' | 'N') {
                    return lx.err();
                }
                lx.i += 2;
                if n == '\n' {
                    lx.line += 1;
                    if raw {
                        val.push_str("\\\n");
                    }
                    continue;
                }
                if raw {
                    val.push('\\');
                    val.push(n);
                    continue;
                }
                escape(lx, n, kind, &mut val)?;
            }
            '{' | '}' if kind == SKind::F => {
                if lx.peek(1) == Some(c) {
                    lx.i += 2;
                    continue;
                }
                if c == '}' {
                    return lx.err();
                }
                lx.i += 1;
                fstring_field(lx, q)?;
            }
            _ => {
                if kind == SKind::Bytes && !c.is_ascii() {
                    return lx.err();
                }
                val.push(c);
                lx.i += 1;
            }
        }
    }
    Ok(T::Str(kind, (kind == SKind::Str).then_some(val)))
}

fn escape(lx: &mut Lexer, n: char, kind: SKind, val: &mut String) -> R<()> {
    let simple = match n {
        '\\' => Some('\\'),
        '\'' => Some('\''),
        '"' => Some('"'),
        'a' => Some('\x07'),
        'b' => Some('\x08'),
        'f' => Some('\x0c'),
        'n' => Some('\n'),
        'r' => Some('\r'),
        't' => Some('\t'),
        'v' => Some('\x0b'),
        _ => None,
    };
    if let Some(s) = simple {
        val.push(s);
        return Ok(());
    }
    let hex = |lx: &mut Lexer, n: usize| -> R<u32> {
        let s: String = (0..n).filter_map(|k| lx.peek(k)).collect();
        if s.chars().count() != n || !s.chars().all(|c| c.is_ascii_hexdigit()) {
            return lx.err();
        }
        lx.i += n;
        Ok(u32::from_str_radix(&s, 16).unwrap())
    };
    let code = match n {
        '0'..='7' => {
            let mut v = n.to_digit(8).unwrap();
            for _ in 0..2 {
                match lx.peek(0).and_then(|c| c.to_digit(8)) {
                    Some(d) => {
                        v = v * 8 + d;
                        lx.i += 1;
                    }
                    None => break,
                }
            }
            v
        }
        'x' => hex(lx, 2)?,
        'u' if kind != SKind::Bytes => hex(lx, 4)?,
        'U' if kind != SKind::Bytes => hex(lx, 8)?,
        'N' if kind != SKind::Bytes => return lx.err(), // named escapes: not read here
        _ => {
            // an unknown escape keeps its backslash (a SyntaxWarning, not an error)
            val.push('\\');
            val.push(n);
            return Ok(());
        }
    };
    match char::from_u32(code) {
        Some(ch) => {
            val.push(ch);
            Ok(())
        }
        None => lx.err(), // a lone surrogate
    }
}

/// One `{...}` replacement field of an f-string, from after its `{`. Read only when certain: an
/// expression with no call, comment, backslash or quote of the f-string's own kind, then an
/// optional `=`, `!r`/`!s`/`!a`, and a format spec without nested fields.
fn fstring_field(lx: &mut Lexer, q: char) -> R<()> {
    let mut expr = String::new();
    let mut depth = 0usize;
    loop {
        let Some(c) = lx.peek(0) else { return lx.err() };
        match c {
            '(' | '#' | '\\' | '\n' => return lx.err(),
            '[' | '{' => depth += 1,
            ']' | '}' if depth > 0 => depth -= 1,
            '}' | ':' if depth == 0 => break,
            '!' if depth == 0 && lx.peek(1) != Some('=') => break,
            '\'' | '"' => {
                if c == q {
                    return lx.err();
                }
                expr.push(c);
                lx.i += 1;
                loop {
                    match lx.peek(0) {
                        None | Some('\n' | '\\') => return lx.err(),
                        Some(d) if d == q => return lx.err(),
                        Some(d) => {
                            expr.push(d);
                            lx.i += 1;
                            if d == c {
                                break;
                            }
                        }
                    }
                }
                continue;
            }
            _ => {}
        }
        expr.push(c);
        lx.i += 1;
    }
    let trimmed = expr.trim_end();
    let expr = match trimmed.strip_suffix('=') {
        Some(e) if !e.ends_with(['=', '!', '<', '>']) => e.to_string(),
        _ => expr,
    };
    // the expression must read as one
    let line = lx.line;
    let toks = tokenize(&format!("({expr}\n)")).map_err(|_| Unread { line })?;
    let mut p = Parser { toks, i: 0 };
    let ok = p.eat_op("(")
        && (if p.at_kw("yield") {
            p.yield_expr().is_ok()
        } else {
            p.star_expressions().is_ok()
        })
        && p.eat_op(")")
        && p.at(&T::Newline);
    if !ok {
        return lx.err();
    }
    if lx.peek(0) == Some('!') {
        lx.i += 1;
        if !matches!(lx.peek(0), Some('r' | 's' | 'a')) {
            return lx.err();
        }
        lx.i += 1;
    }
    if lx.peek(0) == Some(':') {
        lx.i += 1;
        loop {
            match lx.peek(0) {
                None | Some('{' | '\n' | '\\') => return lx.err(),
                Some(d) if d == q => return lx.err(),
                Some('}') => break,
                Some(_) => lx.i += 1,
            }
        }
    }
    if lx.peek(0) != Some('}') {
        return lx.err();
    }
    lx.i += 1;
    Ok(())
}

// parser -------------------------------------------------------------------------------------

struct Parser {
    toks: Vec<Tok>,
    i: usize,
}

fn other(line: usize, kids: Vec<Node>) -> Node {
    Node::new(K::Other, line, kids)
}

impl Parser {
    fn tok(&self) -> &Tok {
        &self.toks[self.i.min(self.toks.len() - 1)]
    }
    fn peek_t(&self, k: usize) -> &T {
        &self.toks[(self.i + k).min(self.toks.len() - 1)].t
    }
    fn line(&self) -> usize {
        self.tok().line
    }
    fn err<X>(&self) -> R<X> {
        Err(Unread { line: self.line() })
    }
    fn at(&self, t: &T) -> bool {
        &self.tok().t == t
    }
    fn at_op(&self, op: &str) -> bool {
        matches!(&self.tok().t, T::Op(o) if *o == op)
    }
    fn at_kw(&self, kw: &str) -> bool {
        matches!(&self.tok().t, T::Name(n) if n == kw)
    }
    fn at_for(&self) -> bool {
        self.at_kw("for") || (self.at_kw("async") && matches!(self.peek_t(1), T::Name(f) if f == "for"))
    }
    fn eat_op(&mut self, op: &str) -> bool {
        let hit = self.at_op(op);
        self.i += hit as usize;
        hit
    }
    fn eat_kw(&mut self, kw: &str) -> bool {
        let hit = self.at_kw(kw);
        self.i += hit as usize;
        hit
    }
    fn expect_op(&mut self, op: &str) -> R<()> {
        if self.eat_op(op) { Ok(()) } else { self.err() }
    }
    fn expect_kw(&mut self, kw: &str) -> R<()> {
        if self.eat_kw(kw) { Ok(()) } else { self.err() }
    }
    fn name(&mut self) -> R<String> {
        match &self.tok().t {
            T::Name(n) if !is_kw(n) => {
                let n = n.clone();
                self.i += 1;
                Ok(n)
            }
            _ => self.err(),
        }
    }

    /// Can the current token start an expression?
    fn starts_expr(&self) -> bool {
        match &self.tok().t {
            T::Name(n) => !is_kw(n) || matches!(n.as_str(), "True" | "False" | "None" | "lambda" | "not" | "await"),
            T::Num(_) | T::Str(..) => true,
            T::Op(o) => matches!(*o, "(" | "[" | "{" | "-" | "+" | "~" | "*" | "..."),
            _ => false,
        }
    }

    // statements -----------------------------------------------------------------------------

    fn block(&mut self) -> R<Vec<Node>> {
        self.expect_op(":")?;
        let mut body = Vec::new();
        if self.at(&T::Newline) {
            self.i += 1;
            if !self.at(&T::Indent) {
                return self.err();
            }
            self.i += 1;
            while !self.at(&T::Dedent) {
                if self.at(&T::End) {
                    return self.err();
                }
                self.statement(&mut body)?;
            }
            self.i += 1;
        } else {
            self.simple_stmts(&mut body)?;
        }
        Ok(body)
    }

    fn statement(&mut self, out: &mut Vec<Node>) -> R<()> {
        let line = self.line();
        if self.eat_op("@") {
            let mut decorators = vec![self.named_expression()?];
            loop {
                if !self.at(&T::Newline) {
                    return self.err();
                }
                self.i += 1;
                if !self.eat_op("@") {
                    break;
                }
                decorators.push(self.named_expression()?);
            }
            let line = self.line();
            self.eat_kw("async");
            let (mut node, returns) = if self.at_kw("def") {
                self.funcdef(line)?
            } else if self.at_kw("class") {
                (self.classdef(line)?, None)
            } else {
                return self.err();
            };
            node.kids.extend(decorators);
            node.kids.extend(returns);
            out.push(node);
            return Ok(());
        }
        let word = match &self.tok().t {
            T::Name(n) => n.clone(),
            _ => return self.simple_stmts(out),
        };
        let node = match word.as_str() {
            "def" => {
                let (mut n, r) = self.funcdef(line)?;
                n.kids.extend(r);
                n
            }
            "class" => self.classdef(line)?,
            "async" => {
                self.i += 1;
                if self.at_kw("def") {
                    let (mut n, r) = self.funcdef(line)?;
                    n.kids.extend(r);
                    n
                } else if self.at_kw("for") {
                    self.for_stmt(line)?
                } else if self.at_kw("with") {
                    self.with_stmt(line)?
                } else {
                    return self.err();
                }
            }
            "if" => {
                self.i += 1;
                self.if_rest(line)?
            }
            "while" => {
                self.i += 1;
                let mut kids = vec![self.named_expression()?];
                kids.extend(self.block()?);
                if self.eat_kw("else") {
                    kids.extend(self.block()?);
                }
                other(line, kids)
            }
            "for" => self.for_stmt(line)?,
            "with" => self.with_stmt(line)?,
            "try" => self.try_stmt(line)?,
            _ => return self.simple_stmts(out),
        };
        out.push(node);
        Ok(())
    }

    fn simple_stmts(&mut self, out: &mut Vec<Node>) -> R<()> {
        loop {
            out.push(self.simple_stmt()?);
            if self.eat_op(";") && !self.at(&T::Newline) {
                continue;
            }
            break;
        }
        if !self.at(&T::Newline) {
            return self.err();
        }
        self.i += 1;
        Ok(())
    }

    fn simple_stmt(&mut self) -> R<Node> {
        let line = self.line();
        let word = match &self.tok().t {
            T::Name(n) => n.clone(),
            _ => String::new(),
        };
        match word.as_str() {
            "pass" | "break" | "continue" => {
                self.i += 1;
                return Ok(other(line, vec![]));
            }
            "return" => {
                self.i += 1;
                let mut kids = vec![];
                if self.starts_expr() {
                    kids.push(self.star_expressions()?);
                }
                return Ok(other(line, kids));
            }
            "raise" => {
                self.i += 1;
                let mut kids = vec![];
                if self.starts_expr() {
                    kids.push(self.expression()?);
                    if self.eat_kw("from") {
                        kids.push(self.expression()?);
                    }
                }
                return Ok(other(line, kids));
            }
            "global" | "nonlocal" => {
                self.i += 1;
                self.name()?;
                while self.eat_op(",") {
                    self.name()?;
                }
                return Ok(other(line, vec![]));
            }
            "del" => {
                self.i += 1;
                let mut kids = vec![self.bitwise_or()?];
                while self.eat_op(",") {
                    if !self.starts_expr() {
                        break;
                    }
                    kids.push(self.bitwise_or()?);
                }
                if !kids.iter().all(del_target) {
                    return self.err();
                }
                return Ok(other(line, kids));
            }
            "assert" => {
                self.i += 1;
                let mut kids = vec![self.expression()?];
                if self.eat_op(",") {
                    kids.push(self.expression()?);
                }
                return Ok(other(line, kids));
            }
            "import" => {
                self.i += 1;
                loop {
                    self.dotted()?;
                    if self.eat_kw("as") {
                        self.name()?;
                    }
                    if !self.eat_op(",") {
                        break;
                    }
                }
                return Ok(other(line, vec![]));
            }
            "from" => {
                self.i += 1;
                let mut dots = 0;
                while self.at_op(".") || self.at_op("...") {
                    dots += 1;
                    self.i += 1;
                }
                if !self.at_kw("import") {
                    self.dotted()?;
                } else if dots == 0 {
                    return self.err();
                }
                self.expect_kw("import")?;
                if !self.eat_op("*") {
                    let paren = self.eat_op("(");
                    loop {
                        self.name()?;
                        if self.eat_kw("as") {
                            self.name()?;
                        }
                        if !self.eat_op(",") || (paren && self.at_op(")")) {
                            break;
                        }
                    }
                    if paren {
                        self.expect_op(")")?;
                    }
                }
                return Ok(other(line, vec![]));
            }
            _ => {}
        }
        // an expression, an assignment, an augmented or annotated assignment
        let first = self.rhs()?;
        if self.eat_op(":") {
            if !single_target(&first) {
                return self.err();
            }
            let mut kids = vec![first, self.expression()?];
            if self.eat_op("=") {
                kids.push(self.rhs()?);
            }
            return Ok(other(line, kids));
        }
        if let T::Op(op) = self.tok().t
            && op.len() >= 2
            && op.ends_with('=')
            && !matches!(op, "==" | "!=" | "<=" | ">=" | ":=")
        {
            if !single_target(&first) {
                return self.err();
            }
            self.i += 1;
            let value = self.rhs()?;
            return Ok(other(line, vec![first, value]));
        }
        if self.at_op("=") {
            let mut targets = vec![first];
            let mut value;
            loop {
                self.expect_op("=")?;
                value = self.rhs()?;
                if !self.at_op("=") {
                    break;
                }
                targets.push(value);
            }
            if !targets.iter().all(|t| star_target(t, true)) {
                return self.err();
            }
            let n = targets.len();
            targets.push(value);
            return Ok(Node::new(K::Assign { ntargets: n }, line, targets));
        }
        Ok(other(line, vec![first]))
    }

    fn rhs(&mut self) -> R<Node> {
        if self.at_kw("yield") {
            self.yield_expr()
        } else {
            self.star_expressions()
        }
    }

    fn dotted(&mut self) -> R<()> {
        self.name()?;
        while self.eat_op(".") {
            self.name()?;
        }
        Ok(())
    }

    fn if_rest(&mut self, line: usize) -> R<Node> {
        let mut kids = vec![self.named_expression()?];
        kids.extend(self.block()?);
        let eline = self.line();
        if self.eat_kw("elif") {
            kids.push(self.if_rest(eline)?);
        } else if self.eat_kw("else") {
            kids.extend(self.block()?);
        }
        Ok(other(line, kids))
    }

    fn for_stmt(&mut self, line: usize) -> R<Node> {
        self.expect_kw("for")?;
        let target = self.targets()?;
        self.expect_kw("in")?;
        let mut kids = vec![target, self.star_expressions()?];
        kids.extend(self.block()?);
        if self.eat_kw("else") {
            kids.extend(self.block()?);
        }
        Ok(other(line, kids))
    }

    fn with_item(&mut self) -> R<Node> {
        let line = self.line();
        let mut kids = vec![self.expression()?];
        if self.eat_kw("as") {
            let t = self.star_target_expr()?;
            if !star_target(&t, false) {
                return self.err();
            }
            kids.push(t);
        }
        Ok(other(line, kids))
    }

    fn with_stmt(&mut self, line: usize) -> R<Node> {
        self.expect_kw("with")?;
        let mut items = None;
        if self.at_op("(") {
            // `with (a as b, c):` is a list of items when it reads as one
            let save = self.i;
            self.i += 1;
            let mut got = Vec::new();
            let read = (|| -> R<()> {
                loop {
                    got.push(self.with_item()?);
                    if !self.eat_op(",") || self.at_op(")") {
                        break;
                    }
                }
                self.expect_op(")")?;
                if !self.at_op(":") {
                    return self.err();
                }
                Ok(())
            })();
            if read.is_ok() {
                items = Some(got);
            } else {
                self.i = save;
            }
        }
        let mut kids = match items {
            Some(i) => i,
            None => {
                let mut i = vec![self.with_item()?];
                while self.eat_op(",") {
                    i.push(self.with_item()?);
                }
                i
            }
        };
        kids.extend(self.block()?);
        Ok(other(line, kids))
    }

    fn try_stmt(&mut self, line: usize) -> R<Node> {
        self.expect_kw("try")?;
        let mut kids = self.block()?;
        let mut handlers = 0;
        let mut star: Option<bool> = None;
        while self.at_kw("except") {
            let hline = self.line();
            self.i += 1;
            let is_star = self.eat_op("*");
            if star.is_some_and(|s| s != is_star) {
                return self.err();
            }
            star = Some(is_star);
            let mut hk = Vec::new();
            if !self.at_op(":") {
                hk.push(self.expression()?);
                if self.eat_kw("as") {
                    self.name()?;
                } else if self.at_op(",") {
                    return self.err(); // `except A, B:` (3.14): not read here
                }
            } else if is_star {
                return self.err();
            }
            hk.extend(self.block()?);
            kids.push(other(hline, hk));
            handlers += 1;
        }
        if self.eat_kw("else") {
            if handlers == 0 {
                return self.err();
            }
            kids.extend(self.block()?);
        }
        if self.eat_kw("finally") {
            kids.extend(self.block()?);
        } else if handlers == 0 {
            return self.err();
        }
        Ok(other(line, kids))
    }

    /// A def: the node (arguments, body) and its return annotation, which follows the
    /// decorators in `_fields` order.
    fn funcdef(&mut self, line: usize) -> R<(Node, Option<Node>)> {
        self.expect_kw("def")?;
        self.name()?;
        if self.at_op("[") {
            return self.err(); // type parameters: not read here
        }
        self.expect_op("(")?;
        let args = self.params(")", true)?;
        self.expect_op(")")?;
        let returns = if self.eat_op("->") {
            Some(self.expression()?)
        } else {
            None
        };
        let mut kids = vec![args];
        kids.extend(self.block()?);
        Ok((other(line, kids), returns))
    }

    fn classdef(&mut self, line: usize) -> R<Node> {
        self.expect_kw("class")?;
        self.name()?;
        if self.at_op("[") {
            return self.err();
        }
        let mut kids = Vec::new();
        if self.eat_op("(") {
            let (args, kws) = self.call_args(false)?;
            kids.extend(args);
            kids.extend(kws);
        }
        kids.extend(self.block()?);
        Ok(other(line, kids))
    }

    /// The parameters of a def (`annotated`) or a lambda, up to `end`: the `arguments` node.
    fn params(&mut self, end: &str, annotated: bool) -> R<Node> {
        let line = self.line();
        let mut posonly: Vec<Node> = Vec::new();
        let mut args: Vec<Node> = Vec::new();
        let mut vararg: Vec<Node> = Vec::new();
        let mut kwonly: Vec<Node> = Vec::new();
        let mut kw_defaults: Vec<Node> = Vec::new();
        let mut kwarg: Vec<Node> = Vec::new();
        let mut defaults: Vec<Node> = Vec::new();
        let (mut seen_slash, mut seen_star, mut seen_default) = (false, false, false);
        let (mut any, mut kw_after_star, mut done) = (false, false, false);
        while !self.at_op(end) {
            if done {
                return self.err();
            }
            if self.eat_op("/") {
                if seen_slash || seen_star || !any {
                    return self.err();
                }
                seen_slash = true;
                posonly.append(&mut args);
            } else if self.eat_op("**") {
                kwarg.extend(self.param(annotated)?);
                done = true;
            } else if self.eat_op("*") {
                if seen_star {
                    return self.err();
                }
                seen_star = true;
                if !self.at_op(",") && !self.at_op(end) {
                    vararg.extend(self.param(annotated)?);
                    kw_after_star = true;
                }
            } else {
                let a = self.param(annotated)?;
                let default = if self.eat_op("=") {
                    Some(self.expression()?)
                } else {
                    None
                };
                if seen_star {
                    kwonly.extend(a);
                    kw_defaults.extend(default);
                    kw_after_star = true;
                } else {
                    if default.is_none() && seen_default {
                        return self.err();
                    }
                    seen_default |= default.is_some();
                    args.extend(a);
                    defaults.extend(default);
                }
                any = true;
            }
            if !self.eat_op(",") {
                break;
            }
        }
        if seen_star && !kw_after_star {
            return self.err();
        }
        let mut kids = posonly;
        kids.extend(args);
        kids.extend(vararg);
        kids.extend(kwonly);
        kids.extend(kw_defaults);
        kids.extend(kwarg);
        kids.extend(defaults);
        Ok(other(line, kids))
    }

    /// A parameter name and annotation: its `arg` node when it holds an annotation.
    fn param(&mut self, annotated: bool) -> R<Option<Node>> {
        let line = self.line();
        self.name()?;
        if annotated && self.eat_op(":") {
            if self.at_op("*") {
                return self.err();
            }
            return Ok(Some(other(line, vec![self.expression()?])));
        }
        Ok(None)
    }

    // expressions ----------------------------------------------------------------------------

    fn star_expressions(&mut self) -> R<Node> {
        let line = self.line();
        let first = self.star_expression()?;
        if !self.at_op(",") {
            return Ok(first);
        }
        let mut elts = vec![first];
        while self.eat_op(",") {
            if !self.starts_expr() {
                break;
            }
            elts.push(self.star_expression()?);
        }
        Ok(Node::new(K::Tuple, line, elts))
    }

    fn star_expression(&mut self) -> R<Node> {
        let line = self.line();
        if self.eat_op("*") {
            let v = self.bitwise_or()?;
            return Ok(Node::new(K::Starred, line, vec![v]));
        }
        self.expression()
    }

    fn star_named_expression(&mut self) -> R<Node> {
        let line = self.line();
        if self.eat_op("*") {
            let v = self.bitwise_or()?;
            return Ok(Node::new(K::Starred, line, vec![v]));
        }
        self.named_expression()
    }

    fn named_expression(&mut self) -> R<Node> {
        if let T::Name(n) = &self.tok().t
            && !is_kw(n)
            && matches!(self.peek_t(1), T::Op(":="))
        {
            let line = self.line();
            let target = Node::new(K::Name(n.clone()), line, vec![]);
            self.i += 2;
            let value = self.expression()?;
            return Ok(other(line, vec![target, value]));
        }
        let e = self.expression()?;
        if self.at_op(":=") {
            return self.err();
        }
        Ok(e)
    }

    fn expression(&mut self) -> R<Node> {
        if self.at_kw("lambda") {
            return self.lambdef();
        }
        let line = self.line();
        let body = self.disjunction()?;
        if self.eat_kw("if") {
            let test = self.disjunction()?;
            self.expect_kw("else")?;
            let orelse = self.expression()?;
            return Ok(other(line, vec![test, body, orelse]));
        }
        Ok(body)
    }

    fn lambdef(&mut self) -> R<Node> {
        let line = self.line();
        self.expect_kw("lambda")?;
        let args = self.params(":", false)?;
        self.expect_op(":")?;
        let body = self.expression()?;
        Ok(other(line, vec![args, body]))
    }

    fn disjunction(&mut self) -> R<Node> {
        let line = self.line();
        let first = self.conjunction()?;
        if !self.at_kw("or") {
            return Ok(first);
        }
        let mut vals = vec![first];
        while self.eat_kw("or") {
            vals.push(self.conjunction()?);
        }
        Ok(other(line, vals))
    }

    fn conjunction(&mut self) -> R<Node> {
        let line = self.line();
        let first = self.inversion()?;
        if !self.at_kw("and") {
            return Ok(first);
        }
        let mut vals = vec![first];
        while self.eat_kw("and") {
            vals.push(self.inversion()?);
        }
        Ok(other(line, vals))
    }

    fn inversion(&mut self) -> R<Node> {
        let line = self.line();
        if self.eat_kw("not") {
            let v = self.inversion()?;
            return Ok(other(line, vec![v]));
        }
        self.comparison()
    }

    fn comp_op(&mut self) -> bool {
        let n = match &self.tok().t {
            T::Op("==" | "!=" | "<" | ">" | "<=" | ">=") => 1,
            T::Name(n) if n == "in" => 1,
            T::Name(n) if n == "is" => {
                if matches!(self.peek_t(1), T::Name(m) if m == "not") {
                    2
                } else {
                    1
                }
            }
            T::Name(n) if n == "not" && matches!(self.peek_t(1), T::Name(m) if m == "in") => 2,
            _ => 0,
        };
        self.i += n;
        n > 0
    }

    fn comparison(&mut self) -> R<Node> {
        let line = self.line();
        let mut kids = vec![self.bitwise_or()?];
        while self.comp_op() {
            kids.push(self.bitwise_or()?);
        }
        if kids.len() == 1 {
            return Ok(kids.pop().unwrap());
        }
        Ok(other(line, kids))
    }

    fn binary(&mut self, ops: &[&str], next: fn(&mut Parser) -> R<Node>) -> R<Node> {
        let line = self.line();
        let mut left = next(self)?;
        while ops.iter().any(|o| self.at_op(o)) {
            self.i += 1;
            let right = next(self)?;
            left = other(line, vec![left, right]);
        }
        Ok(left)
    }

    fn bitwise_or(&mut self) -> R<Node> {
        self.binary(&["|"], Parser::bitwise_xor)
    }
    fn bitwise_xor(&mut self) -> R<Node> {
        self.binary(&["^"], Parser::bitwise_and)
    }
    fn bitwise_and(&mut self) -> R<Node> {
        self.binary(&["&"], Parser::shift)
    }
    fn shift(&mut self) -> R<Node> {
        self.binary(&["<<", ">>"], Parser::sum)
    }
    fn sum(&mut self) -> R<Node> {
        self.binary(&["+", "-"], Parser::term)
    }
    fn term(&mut self) -> R<Node> {
        self.binary(&["*", "/", "//", "%", "@"], Parser::factor)
    }

    fn factor(&mut self) -> R<Node> {
        let line = self.line();
        if self.eat_op("+") || self.eat_op("-") || self.eat_op("~") {
            let v = self.factor()?;
            return Ok(other(line, vec![v]));
        }
        self.power()
    }

    fn power(&mut self) -> R<Node> {
        let line = self.line();
        let base = if self.eat_kw("await") {
            let p = self.primary()?;
            other(line, vec![p])
        } else {
            self.primary()?
        };
        if self.eat_op("**") {
            let exp = self.factor()?;
            return Ok(other(line, vec![base, exp]));
        }
        Ok(base)
    }

    fn primary(&mut self) -> R<Node> {
        let line = self.line();
        let mut node = self.atom()?;
        loop {
            if self.eat_op(".") {
                let attr = self.name()?;
                node = Node::new(K::Attribute(attr), line, vec![node]);
            } else if self.eat_op("(") {
                let (args, kws) = self.call_args(true)?;
                let nargs = args.len();
                let mut kids = vec![node];
                kids.extend(args);
                kids.extend(kws);
                node = Node::new(K::Call { nargs }, line, kids);
            } else if self.eat_op("[") {
                let slice = self.slices()?;
                self.expect_op("]")?;
                node = Node::new(K::Subscript, line, vec![node, slice]);
            } else {
                return Ok(node);
            }
        }
    }

    /// Call (or class) arguments after `(`, through `)`: (positional, keywords).
    fn call_args(&mut self, genexp_ok: bool) -> R<(Vec<Node>, Vec<Node>)> {
        let mut args = Vec::new();
        let mut kws = Vec::new();
        let (mut seen_kw, mut seen_double) = (false, false);
        while !self.at_op(")") {
            let line = self.line();
            if self.eat_op("*") {
                if seen_double {
                    return self.err();
                }
                let v = self.expression()?;
                args.push(Node::new(K::Starred, line, vec![v]));
            } else if self.eat_op("**") {
                let v = self.expression()?;
                kws.push(Node::new(K::Keyword(None), line, vec![v]));
                seen_double = true;
            } else if let T::Name(n) = &self.tok().t
                && !is_kw(n)
                && matches!(self.peek_t(1), T::Op("="))
            {
                let n = n.clone();
                self.i += 2;
                let v = self.expression()?;
                kws.push(Node::new(K::Keyword(Some(n)), line, vec![v]));
                seen_kw = true;
            } else {
                let e = self.named_expression()?;
                if self.at_for() {
                    if !genexp_ok || !args.is_empty() || !kws.is_empty() {
                        return self.err();
                    }
                    let mut kids = vec![e];
                    kids.extend(self.comprehensions()?);
                    args.push(other(line, kids));
                    if !self.at_op(")") {
                        return self.err();
                    }
                    break;
                }
                if seen_kw || seen_double || self.at_op("=") {
                    return self.err();
                }
                args.push(e);
            }
            if !self.eat_op(",") {
                break;
            }
        }
        self.expect_op(")")?;
        Ok((args, kws))
    }

    fn slices(&mut self) -> R<Node> {
        let line = self.line();
        let first = self.slice()?;
        if !self.at_op(",") {
            return Ok(first);
        }
        let mut elts = vec![first];
        while self.eat_op(",") {
            if self.at_op("]") {
                break;
            }
            elts.push(self.slice()?);
        }
        Ok(Node::new(K::Tuple, line, elts))
    }

    fn slice(&mut self) -> R<Node> {
        let line = self.line();
        if self.at_op("*") {
            return self.err();
        }
        let lower = if self.at_op(":") {
            None
        } else {
            let e = self.named_expression()?;
            if !self.at_op(":") {
                return Ok(e);
            }
            Some(e)
        };
        self.expect_op(":")?;
        let mut kids: Vec<Node> = lower.into_iter().collect();
        if !self.at_op(":") && !self.at_op(",") && !self.at_op("]") {
            kids.push(self.expression()?);
        }
        if self.eat_op(":") && !self.at_op(",") && !self.at_op("]") {
            kids.push(self.expression()?);
        }
        Ok(other(line, kids))
    }

    fn comprehensions(&mut self) -> R<Vec<Node>> {
        let mut out = Vec::new();
        while self.at_for() {
            let line = self.line();
            self.eat_kw("async");
            self.expect_kw("for")?;
            let target = self.targets()?;
            self.expect_kw("in")?;
            let mut kids = vec![target, self.disjunction()?];
            while self.eat_kw("if") {
                kids.push(self.disjunction()?);
            }
            out.push(other(line, kids));
        }
        if out.is_empty() {
            return self.err();
        }
        Ok(out)
    }

    /// A `for` target list (star_targets).
    fn targets(&mut self) -> R<Node> {
        let line = self.line();
        let first = self.star_target_expr()?;
        let t = if self.at_op(",") {
            let mut elts = vec![first];
            while self.eat_op(",") {
                if self.at_kw("in") {
                    break;
                }
                elts.push(self.star_target_expr()?);
            }
            Node::new(K::Tuple, line, elts)
        } else {
            first
        };
        if !star_target(&t, true) {
            return self.err();
        }
        Ok(t)
    }

    fn star_target_expr(&mut self) -> R<Node> {
        let line = self.line();
        if self.eat_op("*") {
            let v = self.bitwise_or()?;
            return Ok(Node::new(K::Starred, line, vec![v]));
        }
        self.bitwise_or()
    }

    fn yield_expr(&mut self) -> R<Node> {
        let line = self.line();
        self.expect_kw("yield")?;
        if self.eat_kw("from") {
            let v = self.expression()?;
            return Ok(other(line, vec![v]));
        }
        let mut kids = vec![];
        if self.starts_expr() {
            kids.push(self.star_expressions()?);
        }
        Ok(other(line, kids))
    }

    /// The rest of a display after its first element: a comprehension or more elements.
    fn display(&mut self, line: usize, first: Node, close: &str, k: K) -> R<Node> {
        if self.at_for() {
            if first.k == K::Starred {
                return self.err();
            }
            let mut kids = vec![first];
            kids.extend(self.comprehensions()?);
            self.expect_op(close)?;
            return Ok(other(line, kids));
        }
        let mut elts = vec![first];
        while self.eat_op(",") {
            if self.at_op(close) {
                break;
            }
            elts.push(self.star_named_expression()?);
        }
        self.expect_op(close)?;
        Ok(Node::new(k, line, elts))
    }

    fn atom(&mut self) -> R<Node> {
        let line = self.line();
        let t = self.tok().t.clone();
        match t {
            T::Name(n) => {
                let node = match n.as_str() {
                    "True" => K::Num(1.0),
                    "False" => K::Num(0.0),
                    "None" => K::Const,
                    _ if is_kw(&n) => return self.err(),
                    _ => K::Name(n),
                };
                self.i += 1;
                Ok(Node::new(node, line, vec![]))
            }
            T::Num(v) => {
                self.i += 1;
                Ok(Node::new(v.map_or(K::Const, K::Num), line, vec![]))
            }
            T::Str(..) => {
                let mut kinds = Vec::new();
                let mut value = String::new();
                while let T::Str(k, v) = &self.tok().t {
                    kinds.push(*k);
                    if let Some(v) = v {
                        value.push_str(v);
                    }
                    self.i += 1;
                }
                let bytes = kinds.iter().filter(|k| **k == SKind::Bytes).count();
                if bytes > 0 && bytes < kinds.len() {
                    return self.err();
                }
                let k = if kinds.iter().all(|k| *k == SKind::Str) {
                    K::Str(value)
                } else {
                    K::Const
                };
                Ok(Node::new(k, line, vec![]))
            }
            T::Op("...") => {
                self.i += 1;
                Ok(Node::new(K::Const, line, vec![]))
            }
            T::Op("(") => {
                self.i += 1;
                if self.eat_op(")") {
                    return Ok(Node::new(K::Tuple, line, vec![]));
                }
                if self.at_kw("yield") {
                    let y = self.yield_expr()?;
                    self.expect_op(")")?;
                    return Ok(y);
                }
                let first = self.star_named_expression()?;
                if self.at_op(")") {
                    self.i += 1;
                    if first.k == K::Starred {
                        return self.err();
                    }
                    return Ok(first);
                }
                if !self.at_op(",") && !self.at_for() {
                    return self.err();
                }
                self.display(line, first, ")", K::Tuple)
            }
            T::Op("[") => {
                self.i += 1;
                if self.eat_op("]") {
                    return Ok(Node::new(K::List, line, vec![]));
                }
                let first = self.star_named_expression()?;
                self.display(line, first, "]", K::List)
            }
            T::Op("{") => {
                self.i += 1;
                if self.eat_op("}") {
                    return Ok(other(line, vec![]));
                }
                // a dict holds its keys, then its values; a set its elements
                let mut keys = Vec::new();
                let mut values = Vec::new();
                if self.eat_op("**") {
                    values.push(self.bitwise_or()?);
                } else {
                    let first = self.star_named_expression()?;
                    if first.k == K::Starred || !self.at_op(":") {
                        return self.display(line, first, "}", K::Other);
                    }
                    self.i += 1;
                    let v = self.expression()?;
                    if self.at_for() {
                        let mut kids = vec![first, v];
                        kids.extend(self.comprehensions()?);
                        self.expect_op("}")?;
                        return Ok(other(line, kids));
                    }
                    keys.push(first);
                    values.push(v);
                }
                while self.eat_op(",") {
                    if self.at_op("}") {
                        break;
                    }
                    if self.eat_op("**") {
                        values.push(self.bitwise_or()?);
                    } else {
                        keys.push(self.expression()?);
                        self.expect_op(":")?;
                        values.push(self.expression()?);
                    }
                }
                self.expect_op("}")?;
                keys.extend(values);
                Ok(other(line, keys))
            }
            _ => self.err(),
        }
    }
}

fn single_target(n: &Node) -> bool {
    matches!(n.k, K::Name(_) | K::Attribute(_) | K::Subscript)
}

fn star_target(n: &Node, star_ok: bool) -> bool {
    match &n.k {
        K::Name(_) | K::Attribute(_) | K::Subscript => true,
        K::Starred => star_ok && star_target(&n.kids[0], false),
        K::List | K::Tuple => n.kids.iter().all(|k| star_target(k, true)),
        _ => false,
    }
}

fn del_target(n: &Node) -> bool {
    match &n.k {
        K::Name(_) | K::Attribute(_) | K::Subscript => true,
        K::List | K::Tuple => n.kids.iter().all(del_target),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calls(src: &str) -> Vec<(String, usize)> {
        let t = parse(src).unwrap();
        walk(&t)
            .into_iter()
            .filter(|n| matches!(n.k, K::Call { .. }))
            .map(|n| {
                let f = match &n.kids[0].k {
                    K::Name(s) | K::Attribute(s) => s.clone(),
                    _ => "?".into(),
                };
                (f, n.line)
            })
            .collect()
    }

    #[test]
    fn calls_come_breadth_first() {
        let src = "@d(1)\ndef f(x=g()) -> r():\n    return h(i())\nk(a=m(), *n())\n";
        let got: Vec<String> = calls(src).into_iter().map(|c| c.0).collect();
        // what ast.walk yields for this source (CPython 3.14)
        assert_eq!(got, ["d", "r", "k", "g", "h", "i", "n", "m"]);
    }

    #[test]
    fn rejects_what_it_cannot_read() {
        for bad in [
            "def (:",
            "x = 0777",
            "f(a=1, b)",
            "\"a\" b\"b\"",
            "if x:\n\tpass\n        pass",
            "(*a)",
            "\0",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        for ok in [
            "x: int = 1",
            "with (a as b, c): pass",
            "lambda **k,: 0",
            "*a, *b = c",
            "f\"{x!r:>10}\"",
            "a = b = yield c",
        ] {
            assert!(parse(ok).is_ok(), "{ok:?}");
        }
    }

    #[test]
    fn module_strings_and_values() {
        let t = parse("NS = 'shop'\nX = 'a' \"b\"\nY: str = 'no'\nZ = f'{NS}'\n").unwrap();
        let m = module_strings(&t);
        assert_eq!(m.get("NS").map(String::as_str), Some("shop"));
        assert_eq!(m.get("X").map(String::as_str), Some("ab"));
        assert!(!m.contains_key("Y") && !m.contains_key("Z"));
    }
}
