//! PyYAML's `Reader` and `Scanner` (yaml/reader.py, yaml/scanner.py, PyYAML 6.0), line for line:
//! the tokens, and the errors as the first line of their `str()` (the context, else the
//! problem) — all `catalog_context` reports of an invalid file.

use std::collections::VecDeque;

use tn_model::pyjson::repr_str;

use super::LoadError;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    StreamStart,
    StreamEnd,
    /// name, and the value of a YAML (major, minor) or TAG (handle, prefix) directive
    Directive(String, DirValue),
    DocStart,
    DocEnd,
    BlockSeqStart,
    BlockMapStart,
    BlockEnd,
    FlowSeqStart,
    FlowMapStart,
    FlowSeqEnd,
    FlowMapEnd,
    Key,
    Value,
    BlockEntry,
    FlowEntry,
    Alias(String),
    Anchor(String),
    /// (handle, suffix)
    Tag(Option<String>, String),
    Scalar {
        value: String,
        plain: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum DirValue {
    None,
    /// (major is exactly 1, the version text)
    Yaml(bool),
    Tag(String, String),
}

impl Tok {
    /// `token.id`
    pub fn id(&self) -> &'static str {
        match self {
            Tok::Directive(..) => "<directive>",
            Tok::DocStart => "<document start>",
            Tok::DocEnd => "<document end>",
            Tok::StreamStart => "<stream start>",
            Tok::StreamEnd => "<stream end>",
            Tok::BlockSeqStart => "<block sequence start>",
            Tok::BlockMapStart => "<block mapping start>",
            Tok::BlockEnd => "<block end>",
            Tok::FlowSeqStart => "[",
            Tok::FlowMapStart => "{",
            Tok::FlowSeqEnd => "]",
            Tok::FlowMapEnd => "}",
            Tok::Key => "?",
            Tok::Value => ":",
            Tok::BlockEntry => "-",
            Tok::FlowEntry => ",",
            Tok::Alias(_) => "<alias>",
            Tok::Anchor(_) => "<anchor>",
            Tok::Tag(..) => "<tag>",
            Tok::Scalar { .. } => "<scalar>",
        }
    }
}

struct SimpleKey {
    token_number: usize,
    required: bool,
    index: usize,
    line: usize,
    column: usize,
}

const BREAKZ: &str = "\0\r\n\u{85}\u{2028}\u{2029}";
const BLANKZ: &str = "\0 \t\r\n\u{85}\u{2028}\u{2029}";
const SPACE_BREAKZ: &str = "\0 \r\n\u{85}\u{2028}\u{2029}";
const BREAKS: &str = "\r\n\u{85}\u{2028}\u{2029}";

fn r(c: char) -> String {
    repr_str(c.encode_utf8(&mut [0; 4]))
}

fn err(context: Option<&str>, problem: &str) -> LoadError {
    LoadError::Yaml(context.unwrap_or(problem).to_string())
}

fn alnum(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

pub struct Scanner {
    buf: Vec<char>,
    pointer: usize,
    line: usize,
    column: usize,
    done: bool,
    flow_level: usize,
    tokens: VecDeque<Tok>,
    tokens_taken: usize,
    indent: i64,
    indents: Vec<i64>,
    allow_simple_key: bool,
    /// flow level -> key, in insertion order (a dict's)
    possible_simple_keys: Vec<(usize, SimpleKey)>,
}

/// The characters `Reader.check_printable` refuses.
fn printable(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' '..='~' | '\u{85}' | '\u{A0}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}')
        || c as u32 >= 0x10000
}

impl Scanner {
    pub fn new(text: &str) -> Result<Scanner, LoadError> {
        if let Some(c) = text.chars().find(|c| !printable(*c)) {
            return Err(LoadError::Yaml(format!(
                "unacceptable character #x{:04x}: special characters are not allowed",
                c as u32
            )));
        }
        let mut buf: Vec<char> = text.chars().collect();
        buf.push('\0');
        let mut s = Scanner {
            buf,
            pointer: 0,
            line: 0,
            column: 0,
            done: false,
            flow_level: 0,
            tokens: VecDeque::new(),
            tokens_taken: 0,
            indent: -1,
            indents: vec![],
            allow_simple_key: true,
            possible_simple_keys: vec![],
        };
        s.tokens.push_back(Tok::StreamStart);
        Ok(s)
    }

    // reader ---------------------------------------------------------------------------------

    fn peek_at(&self, k: usize) -> char {
        *self.buf.get(self.pointer + k).unwrap_or(&'\0')
    }

    fn peek(&self) -> char {
        self.peek_at(0)
    }

    fn prefix(&self, n: usize) -> String {
        let end = (self.pointer + n).min(self.buf.len());
        self.buf[self.pointer..end].iter().collect()
    }

    fn forward(&mut self, n: usize) {
        for _ in 0..n {
            let Some(&ch) = self.buf.get(self.pointer) else { return };
            self.pointer += 1;
            if "\n\u{85}\u{2028}\u{2029}".contains(ch) || (ch == '\r' && self.peek() != '\n') {
                self.line += 1;
                self.column = 0;
            } else if ch != '\u{FEFF}' {
                self.column += 1;
            }
        }
    }

    // public ---------------------------------------------------------------------------------

    fn more(&mut self) -> Result<(), LoadError> {
        while self.need_more_tokens()? {
            self.fetch_more_tokens()?;
        }
        Ok(())
    }

    pub fn peek_token(&mut self) -> Result<Option<&Tok>, LoadError> {
        self.more()?;
        Ok(self.tokens.front())
    }

    pub fn get_token(&mut self) -> Result<Option<Tok>, LoadError> {
        self.more()?;
        let t = self.tokens.pop_front();
        if t.is_some() {
            self.tokens_taken += 1;
        }
        Ok(t)
    }

    fn need_more_tokens(&mut self) -> Result<bool, LoadError> {
        if self.done {
            return Ok(false);
        }
        if self.tokens.is_empty() {
            return Ok(true);
        }
        self.stale_possible_simple_keys()?;
        Ok(self.next_possible_simple_key() == Some(self.tokens_taken))
    }

    fn fetch_more_tokens(&mut self) -> Result<(), LoadError> {
        self.scan_to_next_token();
        self.stale_possible_simple_keys()?;
        self.unwind_indent(self.column as i64);
        let ch = self.peek();
        match ch {
            '\0' => return self.fetch_stream_end(),
            '%' if self.check_directive() => return self.fetch_directive(),
            '-' if self.check_document_start() => return self.fetch_document_indicator(Tok::DocStart),
            '.' if self.check_document_end() => return self.fetch_document_indicator(Tok::DocEnd),
            '[' => return self.fetch_flow_collection_start(Tok::FlowSeqStart),
            '{' => return self.fetch_flow_collection_start(Tok::FlowMapStart),
            ']' => return self.fetch_flow_collection_end(Tok::FlowSeqEnd),
            '}' => return self.fetch_flow_collection_end(Tok::FlowMapEnd),
            ',' => return self.fetch_flow_entry(),
            '-' if self.check_block_entry() => return self.fetch_block_entry(),
            '?' if self.check_key() => return self.fetch_key(),
            ':' if self.check_value() => return self.fetch_value(),
            '*' => return self.fetch_anchor(true),
            '&' => return self.fetch_anchor(false),
            '!' => return self.fetch_tag(),
            '|' if self.flow_level == 0 => return self.fetch_block_scalar(false),
            '>' if self.flow_level == 0 => return self.fetch_block_scalar(true),
            '\'' => return self.fetch_flow_scalar(false),
            '"' => return self.fetch_flow_scalar(true),
            _ => {}
        }
        if self.check_plain() {
            return self.fetch_plain();
        }
        Err(err(
            Some("while scanning for the next token"),
            &format!("found character {} that cannot start any token", r(ch)),
        ))
    }

    // simple keys ----------------------------------------------------------------------------

    fn next_possible_simple_key(&self) -> Option<usize> {
        self.possible_simple_keys.iter().map(|(_, k)| k.token_number).min()
    }

    fn stale_possible_simple_keys(&mut self) -> Result<(), LoadError> {
        let (line, index) = (self.line, self.pointer);
        let mut keep = Vec::new();
        for (level, key) in std::mem::take(&mut self.possible_simple_keys) {
            if key.line != line || index - key.index > 1024 {
                if key.required {
                    return Err(err(Some("while scanning a simple key"), "could not find expected ':'"));
                }
            } else {
                keep.push((level, key));
            }
        }
        self.possible_simple_keys = keep;
        Ok(())
    }

    fn save_possible_simple_key(&mut self) -> Result<(), LoadError> {
        let required = self.flow_level == 0 && self.indent == self.column as i64;
        if self.allow_simple_key {
            self.remove_possible_simple_key()?;
            let key = SimpleKey {
                token_number: self.tokens_taken + self.tokens.len(),
                required,
                index: self.pointer,
                line: self.line,
                column: self.column,
            };
            self.possible_simple_keys.push((self.flow_level, key));
        }
        Ok(())
    }

    fn remove_possible_simple_key(&mut self) -> Result<(), LoadError> {
        if let Some(i) = self
            .possible_simple_keys
            .iter()
            .position(|(l, _)| *l == self.flow_level)
        {
            if self.possible_simple_keys[i].1.required {
                return Err(err(Some("while scanning a simple key"), "could not find expected ':'"));
            }
            self.possible_simple_keys.remove(i);
        }
        Ok(())
    }

    // indentation ----------------------------------------------------------------------------

    fn unwind_indent(&mut self, column: i64) {
        if self.flow_level > 0 {
            return;
        }
        while self.indent > column {
            self.indent = self.indents.pop().unwrap_or(-1);
            self.tokens.push_back(Tok::BlockEnd);
        }
    }

    fn add_indent(&mut self, column: i64) -> bool {
        if self.indent < column {
            self.indents.push(self.indent);
            self.indent = column;
            return true;
        }
        false
    }

    // fetchers -------------------------------------------------------------------------------

    fn fetch_stream_end(&mut self) -> Result<(), LoadError> {
        self.unwind_indent(-1);
        self.remove_possible_simple_key()?;
        self.allow_simple_key = false;
        self.possible_simple_keys.clear();
        self.tokens.push_back(Tok::StreamEnd);
        self.done = true;
        Ok(())
    }

    fn fetch_directive(&mut self) -> Result<(), LoadError> {
        self.unwind_indent(-1);
        self.remove_possible_simple_key()?;
        self.allow_simple_key = false;
        let t = self.scan_directive()?;
        self.tokens.push_back(t);
        Ok(())
    }

    fn fetch_document_indicator(&mut self, t: Tok) -> Result<(), LoadError> {
        self.unwind_indent(-1);
        self.remove_possible_simple_key()?;
        self.allow_simple_key = false;
        self.forward(3);
        self.tokens.push_back(t);
        Ok(())
    }

    fn fetch_flow_collection_start(&mut self, t: Tok) -> Result<(), LoadError> {
        self.save_possible_simple_key()?;
        self.flow_level = self.flow_level.wrapping_add(1);
        self.allow_simple_key = true;
        self.forward(1);
        self.tokens.push_back(t);
        Ok(())
    }

    fn fetch_flow_collection_end(&mut self, t: Tok) -> Result<(), LoadError> {
        self.remove_possible_simple_key()?;
        // Python's flow_level goes negative on a stray ']' at level 0 (then reads as truthy)
        self.flow_level = self.flow_level.wrapping_sub(1);
        self.allow_simple_key = false;
        self.forward(1);
        self.tokens.push_back(t);
        Ok(())
    }

    fn fetch_flow_entry(&mut self) -> Result<(), LoadError> {
        self.allow_simple_key = true;
        self.remove_possible_simple_key()?;
        self.forward(1);
        self.tokens.push_back(Tok::FlowEntry);
        Ok(())
    }

    fn fetch_block_entry(&mut self) -> Result<(), LoadError> {
        if self.flow_level == 0 {
            if !self.allow_simple_key {
                return Err(err(None, "sequence entries are not allowed here"));
            }
            if self.add_indent(self.column as i64) {
                self.tokens.push_back(Tok::BlockSeqStart);
            }
        }
        self.allow_simple_key = true;
        self.remove_possible_simple_key()?;
        self.forward(1);
        self.tokens.push_back(Tok::BlockEntry);
        Ok(())
    }

    fn fetch_key(&mut self) -> Result<(), LoadError> {
        if self.flow_level == 0 {
            if !self.allow_simple_key {
                return Err(err(None, "mapping keys are not allowed here"));
            }
            if self.add_indent(self.column as i64) {
                self.tokens.push_back(Tok::BlockMapStart);
            }
        }
        self.allow_simple_key = self.flow_level == 0;
        self.remove_possible_simple_key()?;
        self.forward(1);
        self.tokens.push_back(Tok::Key);
        Ok(())
    }

    fn fetch_value(&mut self) -> Result<(), LoadError> {
        if let Some(i) = self
            .possible_simple_keys
            .iter()
            .position(|(l, _)| *l == self.flow_level)
        {
            let (_, key) = self.possible_simple_keys.remove(i);
            let at = key.token_number - self.tokens_taken;
            self.tokens.insert(at, Tok::Key);
            if self.flow_level == 0 && self.add_indent(key.column as i64) {
                self.tokens.insert(at, Tok::BlockMapStart);
            }
            self.allow_simple_key = false;
        } else {
            if self.flow_level == 0 {
                if !self.allow_simple_key {
                    return Err(err(None, "mapping values are not allowed here"));
                }
                if self.add_indent(self.column as i64) {
                    self.tokens.push_back(Tok::BlockMapStart);
                }
            }
            self.allow_simple_key = self.flow_level == 0;
            self.remove_possible_simple_key()?;
        }
        self.forward(1);
        self.tokens.push_back(Tok::Value);
        Ok(())
    }

    fn fetch_anchor(&mut self, alias: bool) -> Result<(), LoadError> {
        self.save_possible_simple_key()?;
        self.allow_simple_key = false;
        let t = self.scan_anchor(alias)?;
        self.tokens.push_back(t);
        Ok(())
    }

    fn fetch_tag(&mut self) -> Result<(), LoadError> {
        self.save_possible_simple_key()?;
        self.allow_simple_key = false;
        let t = self.scan_tag()?;
        self.tokens.push_back(t);
        Ok(())
    }

    fn fetch_block_scalar(&mut self, folded: bool) -> Result<(), LoadError> {
        self.allow_simple_key = true;
        self.remove_possible_simple_key()?;
        let t = self.scan_block_scalar(folded)?;
        self.tokens.push_back(t);
        Ok(())
    }

    fn fetch_flow_scalar(&mut self, double: bool) -> Result<(), LoadError> {
        self.save_possible_simple_key()?;
        self.allow_simple_key = false;
        let t = self.scan_flow_scalar(double)?;
        self.tokens.push_back(t);
        Ok(())
    }

    fn fetch_plain(&mut self) -> Result<(), LoadError> {
        self.save_possible_simple_key()?;
        self.allow_simple_key = false;
        let t = self.scan_plain();
        self.tokens.push_back(t);
        Ok(())
    }

    // checkers -------------------------------------------------------------------------------

    fn check_directive(&self) -> bool {
        self.column == 0
    }

    fn check_document_start(&self) -> bool {
        self.column == 0 && self.prefix(3) == "---" && BLANKZ.contains(self.peek_at(3))
    }

    fn check_document_end(&self) -> bool {
        self.column == 0 && self.prefix(3) == "..." && BLANKZ.contains(self.peek_at(3))
    }

    fn check_block_entry(&self) -> bool {
        BLANKZ.contains(self.peek_at(1))
    }

    fn check_key(&self) -> bool {
        self.flow_level != 0 || BLANKZ.contains(self.peek_at(1))
    }

    fn check_value(&self) -> bool {
        self.check_key()
    }

    fn check_plain(&self) -> bool {
        let ch = self.peek();
        !"\0 \t\r\n\u{85}\u{2028}\u{2029}-?:,[]{}#&*!|>'\"%@`".contains(ch)
            || (!BLANKZ.contains(self.peek_at(1)) && (ch == '-' || (self.flow_level == 0 && "?:".contains(ch))))
    }

    // scanners -------------------------------------------------------------------------------

    fn scan_to_next_token(&mut self) {
        if self.pointer == 0 && self.peek() == '\u{FEFF}' {
            self.forward(1);
        }
        loop {
            while self.peek() == ' ' {
                self.forward(1);
            }
            if self.peek() == '#' {
                while !BREAKZ.contains(self.peek()) {
                    self.forward(1);
                }
            }
            if !self.scan_line_break().is_empty() {
                if self.flow_level == 0 {
                    self.allow_simple_key = true;
                }
            } else {
                break;
            }
        }
    }

    fn scan_directive(&mut self) -> Result<Tok, LoadError> {
        const CTX: Option<&str> = Some("while scanning a directive");
        self.forward(1);
        let name = self.scan_directive_name()?;
        let value = if name == "YAML" {
            self.scan_yaml_directive_value()?
        } else if name == "TAG" {
            self.scan_tag_directive_value()?
        } else {
            while !BREAKZ.contains(self.peek()) {
                self.forward(1);
            }
            DirValue::None
        };
        // scan_directive_ignored_line
        while self.peek() == ' ' {
            self.forward(1);
        }
        if self.peek() == '#' {
            while !BREAKZ.contains(self.peek()) {
                self.forward(1);
            }
        }
        let ch = self.peek();
        if !BREAKZ.contains(ch) {
            return Err(err(
                CTX,
                &format!("expected a comment or a line break, but found {}", r(ch)),
            ));
        }
        self.scan_line_break();
        Ok(Tok::Directive(name, value))
    }

    fn scan_directive_name(&mut self) -> Result<String, LoadError> {
        const CTX: Option<&str> = Some("while scanning a directive");
        let mut length = 0;
        while alnum(self.peek_at(length)) {
            length += 1;
        }
        if length == 0 {
            return Err(err(
                CTX,
                &format!(
                    "expected alphabetic or numeric character, but found {}",
                    r(self.peek_at(0))
                ),
            ));
        }
        let value = self.prefix(length);
        self.forward(length);
        let ch = self.peek();
        if !SPACE_BREAKZ.contains(ch) {
            return Err(err(
                CTX,
                &format!("expected alphabetic or numeric character, but found {}", r(ch)),
            ));
        }
        Ok(value)
    }

    fn scan_yaml_directive_value(&mut self) -> Result<DirValue, LoadError> {
        const CTX: Option<&str> = Some("while scanning a directive");
        while self.peek() == ' ' {
            self.forward(1);
        }
        let major = self.scan_yaml_directive_number()?;
        if self.peek() != '.' {
            return Err(err(
                CTX,
                &format!("expected a digit or '.', but found {}", r(self.peek())),
            ));
        }
        self.forward(1);
        self.scan_yaml_directive_number()?;
        if !SPACE_BREAKZ.contains(self.peek()) {
            return Err(err(
                CTX,
                &format!("expected a digit or ' ', but found {}", r(self.peek())),
            ));
        }
        Ok(DirValue::Yaml(major.trim_start_matches('0') == "1"))
    }

    fn scan_yaml_directive_number(&mut self) -> Result<String, LoadError> {
        let ch = self.peek();
        if !ch.is_ascii_digit() {
            return Err(err(
                Some("while scanning a directive"),
                &format!("expected a digit, but found {}", r(ch)),
            ));
        }
        let mut length = 0;
        while self.peek_at(length).is_ascii_digit() {
            length += 1;
        }
        let v = self.prefix(length);
        self.forward(length);
        Ok(v)
    }

    fn scan_tag_directive_value(&mut self) -> Result<DirValue, LoadError> {
        const CTX: Option<&str> = Some("while scanning a directive");
        while self.peek() == ' ' {
            self.forward(1);
        }
        let handle = self.scan_tag_handle("directive")?;
        if self.peek() != ' ' {
            return Err(err(CTX, &format!("expected ' ', but found {}", r(self.peek()))));
        }
        while self.peek() == ' ' {
            self.forward(1);
        }
        let prefix = self.scan_tag_uri("directive")?;
        if !SPACE_BREAKZ.contains(self.peek()) {
            return Err(err(CTX, &format!("expected ' ', but found {}", r(self.peek()))));
        }
        Ok(DirValue::Tag(handle, prefix))
    }

    fn scan_anchor(&mut self, alias: bool) -> Result<Tok, LoadError> {
        let ctx = if alias {
            "while scanning an alias"
        } else {
            "while scanning an anchor"
        };
        self.forward(1);
        let mut length = 0;
        while alnum(self.peek_at(length)) {
            length += 1;
        }
        if length == 0 {
            return Err(err(
                Some(ctx),
                &format!(
                    "expected alphabetic or numeric character, but found {}",
                    r(self.peek_at(0))
                ),
            ));
        }
        let value = self.prefix(length);
        self.forward(length);
        let ch = self.peek();
        if !"\0 \t\r\n\u{85}\u{2028}\u{2029}?:,]}%@`".contains(ch) {
            return Err(err(
                Some(ctx),
                &format!("expected alphabetic or numeric character, but found {}", r(ch)),
            ));
        }
        Ok(if alias { Tok::Alias(value) } else { Tok::Anchor(value) })
    }

    fn scan_tag(&mut self) -> Result<Tok, LoadError> {
        let mut ch = self.peek_at(1);
        let (handle, suffix);
        if ch == '<' {
            handle = None;
            self.forward(2);
            suffix = self.scan_tag_uri("tag")?;
            if self.peek() != '>' {
                return Err(err(
                    Some("while parsing a tag"),
                    &format!("expected '>', but found {}", r(self.peek())),
                ));
            }
            self.forward(1);
        } else if BLANKZ.contains(ch) {
            handle = None;
            suffix = "!".to_string();
            self.forward(1);
        } else {
            let mut length = 1;
            let mut use_handle = false;
            while !SPACE_BREAKZ.contains(ch) {
                if ch == '!' {
                    use_handle = true;
                    break;
                }
                length += 1;
                ch = self.peek_at(length);
            }
            if use_handle {
                handle = Some(self.scan_tag_handle("tag")?);
            } else {
                handle = Some("!".to_string());
                self.forward(1);
            }
            suffix = self.scan_tag_uri("tag")?;
        }
        let ch = self.peek();
        if !SPACE_BREAKZ.contains(ch) {
            return Err(err(
                Some("while scanning a tag"),
                &format!("expected ' ', but found {}", r(ch)),
            ));
        }
        Ok(Tok::Tag(handle, suffix))
    }

    fn scan_block_scalar(&mut self, folded: bool) -> Result<Tok, LoadError> {
        const CTX: Option<&str> = Some("while scanning a block scalar");
        let mut chunks = String::new();
        self.forward(1);
        // indicators
        let (mut chomping, mut increment): (Option<bool>, Option<usize>) = (None, None);
        let mut ch = self.peek();
        if ch == '+' || ch == '-' {
            chomping = Some(ch == '+');
            self.forward(1);
            ch = self.peek();
            if ch.is_ascii_digit() {
                increment = Some(ch as usize - '0' as usize);
                if increment == Some(0) {
                    return Err(err(CTX, "expected indentation indicator in the range 1-9, but found 0"));
                }
                self.forward(1);
            }
        } else if ch.is_ascii_digit() {
            increment = Some(ch as usize - '0' as usize);
            if increment == Some(0) {
                return Err(err(CTX, "expected indentation indicator in the range 1-9, but found 0"));
            }
            self.forward(1);
            ch = self.peek();
            if ch == '+' || ch == '-' {
                chomping = Some(ch == '+');
                self.forward(1);
            }
        }
        let ch = self.peek();
        if !SPACE_BREAKZ.contains(ch) {
            return Err(err(
                CTX,
                &format!("expected chomping or indentation indicators, but found {}", r(ch)),
            ));
        }
        // ignored line
        while self.peek() == ' ' {
            self.forward(1);
        }
        if self.peek() == '#' {
            while !BREAKZ.contains(self.peek()) {
                self.forward(1);
            }
        }
        let ch = self.peek();
        if !BREAKZ.contains(ch) {
            return Err(err(
                CTX,
                &format!("expected a comment or a line break, but found {}", r(ch)),
            ));
        }
        self.scan_line_break();

        let min_indent = (self.indent + 1).max(1) as usize;
        let (mut breaks, indent);
        match increment {
            None => {
                let (b, max_indent) = self.scan_block_scalar_indentation();
                breaks = b;
                indent = min_indent.max(max_indent);
            }
            Some(inc) => {
                indent = min_indent + inc - 1;
                breaks = self.scan_block_scalar_breaks(indent);
            }
        }
        let mut line_break = String::new();
        while self.column == indent && self.peek() != '\0' {
            chunks.push_str(&breaks.concat());
            let leading_non_space = !" \t".contains(self.peek());
            let mut length = 0;
            while !BREAKZ.contains(self.peek_at(length)) {
                length += 1;
            }
            chunks.push_str(&self.prefix(length));
            self.forward(length);
            line_break = self.scan_line_break();
            breaks = self.scan_block_scalar_breaks(indent);
            if self.column == indent && self.peek() != '\0' {
                if folded && line_break == "\n" && leading_non_space && !" \t".contains(self.peek()) {
                    if breaks.is_empty() {
                        chunks.push(' ');
                    }
                } else {
                    chunks.push_str(&line_break);
                }
            } else {
                break;
            }
        }
        if chomping != Some(false) {
            chunks.push_str(&line_break);
        }
        if chomping == Some(true) {
            chunks.push_str(&breaks.concat());
        }
        Ok(Tok::Scalar {
            value: chunks,
            plain: false,
        })
    }

    fn scan_block_scalar_indentation(&mut self) -> (Vec<String>, usize) {
        let mut chunks = Vec::new();
        let mut max_indent = 0;
        while " \r\n\u{85}\u{2028}\u{2029}".contains(self.peek()) {
            if self.peek() != ' ' {
                chunks.push(self.scan_line_break());
            } else {
                self.forward(1);
                max_indent = max_indent.max(self.column);
            }
        }
        (chunks, max_indent)
    }

    fn scan_block_scalar_breaks(&mut self, indent: usize) -> Vec<String> {
        let mut chunks = Vec::new();
        while self.column < indent && self.peek() == ' ' {
            self.forward(1);
        }
        while BREAKS.contains(self.peek()) {
            chunks.push(self.scan_line_break());
            while self.column < indent && self.peek() == ' ' {
                self.forward(1);
            }
        }
        chunks
    }

    fn scan_flow_scalar(&mut self, double: bool) -> Result<Tok, LoadError> {
        let mut chunks = String::new();
        let quote = self.peek();
        self.forward(1);
        self.scan_flow_scalar_non_spaces(double, &mut chunks)?;
        while self.peek() != quote {
            self.scan_flow_scalar_spaces(double, &mut chunks)?;
            self.scan_flow_scalar_non_spaces(double, &mut chunks)?;
        }
        self.forward(1);
        Ok(Tok::Scalar {
            value: chunks,
            plain: false,
        })
    }

    fn scan_flow_scalar_non_spaces(&mut self, double: bool, chunks: &mut String) -> Result<(), LoadError> {
        const CTX: Option<&str> = Some("while scanning a double-quoted scalar");
        loop {
            let mut length = 0;
            while !"'\"\\\0 \t\r\n\u{85}\u{2028}\u{2029}".contains(self.peek_at(length)) {
                length += 1;
            }
            if length > 0 {
                chunks.push_str(&self.prefix(length));
                self.forward(length);
            }
            let ch = self.peek();
            if !double && ch == '\'' && self.peek_at(1) == '\'' {
                chunks.push('\'');
                self.forward(2);
            } else if (double && ch == '\'') || (!double && (ch == '"' || ch == '\\')) {
                chunks.push(ch);
                self.forward(1);
            } else if double && ch == '\\' {
                self.forward(1);
                let ch = self.peek();
                let rep = match ch {
                    '0' => Some('\0'),
                    'a' => Some('\x07'),
                    'b' => Some('\x08'),
                    't' | '\t' => Some('\t'),
                    'n' => Some('\n'),
                    'v' => Some('\x0b'),
                    'f' => Some('\x0c'),
                    'r' => Some('\r'),
                    'e' => Some('\x1b'),
                    ' ' => Some(' '),
                    '"' => Some('"'),
                    '\\' => Some('\\'),
                    '/' => Some('/'),
                    'N' => Some('\u{85}'),
                    '_' => Some('\u{A0}'),
                    'L' => Some('\u{2028}'),
                    'P' => Some('\u{2029}'),
                    _ => None,
                };
                if let Some(c) = rep {
                    chunks.push(c);
                    self.forward(1);
                } else if let Some(length) = match ch {
                    'x' => Some(2),
                    'u' => Some(4),
                    'U' => Some(8),
                    _ => None,
                } {
                    self.forward(1);
                    for k in 0..length {
                        if !self.peek_at(k).is_ascii_hexdigit() {
                            return Err(err(
                                CTX,
                                &format!(
                                    "expected escape sequence of {length} hexadecimal numbers, but found {}",
                                    r(self.peek_at(k))
                                ),
                            ));
                        }
                    }
                    let code = u32::from_str_radix(&self.prefix(length), 16).unwrap_or(u32::MAX);
                    if code > 0x10FFFF {
                        return Err(LoadError::Value("chr() arg not in range(0x110000)".into()));
                    }
                    let Some(c) = char::from_u32(code) else {
                        return Err(LoadError::NotPorted(
                            "a YAML string with a lone surrogate escape (\\ud800-\\udfff)".into(),
                        ));
                    };
                    chunks.push(c);
                    self.forward(length);
                } else if BREAKS.contains(ch) {
                    self.scan_line_break();
                    let b = self.scan_flow_scalar_breaks()?;
                    chunks.push_str(&b.concat());
                } else {
                    return Err(err(CTX, &format!("found unknown escape character {}", r(ch))));
                }
            } else {
                return Ok(());
            }
        }
    }

    fn scan_flow_scalar_spaces(&mut self, _double: bool, chunks: &mut String) -> Result<(), LoadError> {
        let mut length = 0;
        while " \t".contains(self.peek_at(length)) {
            length += 1;
        }
        let whitespaces = self.prefix(length);
        self.forward(length);
        let ch = self.peek();
        if ch == '\0' {
            return Err(err(
                Some("while scanning a quoted scalar"),
                "found unexpected end of stream",
            ));
        } else if BREAKS.contains(ch) {
            let line_break = self.scan_line_break();
            let breaks = self.scan_flow_scalar_breaks()?;
            if line_break != "\n" {
                chunks.push_str(&line_break);
            } else if breaks.is_empty() {
                chunks.push(' ');
            }
            chunks.push_str(&breaks.concat());
        } else {
            chunks.push_str(&whitespaces);
        }
        Ok(())
    }

    fn scan_flow_scalar_breaks(&mut self) -> Result<Vec<String>, LoadError> {
        let mut chunks = Vec::new();
        loop {
            let prefix = self.prefix(3);
            if (prefix == "---" || prefix == "...") && BLANKZ.contains(self.peek_at(3)) {
                return Err(err(
                    Some("while scanning a quoted scalar"),
                    "found unexpected document separator",
                ));
            }
            while " \t".contains(self.peek()) {
                self.forward(1);
            }
            if BREAKS.contains(self.peek()) {
                chunks.push(self.scan_line_break());
            } else {
                return Ok(chunks);
            }
        }
    }

    fn scan_plain(&mut self) -> Tok {
        let mut chunks = String::new();
        let indent = self.indent + 1;
        let mut spaces: Vec<String> = Vec::new();
        loop {
            let mut length = 0;
            if self.peek() == '#' {
                break;
            }
            loop {
                let ch = self.peek_at(length);
                let next = self.peek_at(length + 1);
                if BLANKZ.contains(ch)
                    || (ch == ':' && (BLANKZ.contains(next) || (self.flow_level != 0 && ",[]{}".contains(next))))
                    || (self.flow_level != 0 && ",?[]{}".contains(ch))
                {
                    break;
                }
                length += 1;
            }
            if length == 0 {
                break;
            }
            self.allow_simple_key = false;
            chunks.push_str(&spaces.concat());
            chunks.push_str(&self.prefix(length));
            self.forward(length);
            match self.scan_plain_spaces() {
                None => break,
                Some(s) => {
                    spaces = s;
                    if spaces.is_empty()
                        || self.peek() == '#'
                        || (self.flow_level == 0 && (self.column as i64) < indent)
                    {
                        break;
                    }
                }
            }
        }
        Tok::Scalar {
            value: chunks,
            plain: true,
        }
    }

    /// None where Python returns None (a document separator follows).
    fn scan_plain_spaces(&mut self) -> Option<Vec<String>> {
        let mut chunks = Vec::new();
        let mut length = 0;
        while self.peek_at(length) == ' ' {
            length += 1;
        }
        let whitespaces = self.prefix(length);
        self.forward(length);
        let ch = self.peek();
        if BREAKS.contains(ch) {
            let line_break = self.scan_line_break();
            self.allow_simple_key = true;
            let sep = |s: &Scanner| {
                let p = s.prefix(3);
                (p == "---" || p == "...") && BLANKZ.contains(s.peek_at(3))
            };
            if sep(self) {
                return None;
            }
            let mut breaks = Vec::new();
            while " \r\n\u{85}\u{2028}\u{2029}".contains(self.peek()) {
                if self.peek() == ' ' {
                    self.forward(1);
                } else {
                    breaks.push(self.scan_line_break());
                    if sep(self) {
                        return None;
                    }
                }
            }
            if line_break != "\n" {
                chunks.push(line_break);
            } else if breaks.is_empty() {
                chunks.push(" ".to_string());
            }
            chunks.extend(breaks);
        } else if !whitespaces.is_empty() {
            chunks.push(whitespaces);
        }
        Some(chunks)
    }

    fn scan_tag_handle(&mut self, name: &str) -> Result<String, LoadError> {
        let ctx = format!("while scanning a {name}");
        let ch = self.peek();
        if ch != '!' {
            return Err(err(Some(&ctx), &format!("expected '!', but found {}", r(ch))));
        }
        let mut length = 1;
        let mut ch = self.peek_at(length);
        if ch != ' ' {
            while alnum(ch) {
                length += 1;
                ch = self.peek_at(length);
            }
            if ch != '!' {
                self.forward(length);
                return Err(err(Some(&ctx), &format!("expected '!', but found {}", r(ch))));
            }
            length += 1;
        }
        let value = self.prefix(length);
        self.forward(length);
        Ok(value)
    }

    fn scan_tag_uri(&mut self, name: &str) -> Result<String, LoadError> {
        let mut chunks = String::new();
        let mut length = 0;
        let mut ch = self.peek_at(length);
        while ch.is_ascii_alphanumeric() || "-;/?:@&=+$,_.!~*'()[]%".contains(ch) {
            if ch == '%' {
                chunks.push_str(&self.prefix(length));
                self.forward(length);
                length = 0;
                chunks.push_str(&self.scan_uri_escapes(name)?);
            } else {
                length += 1;
            }
            ch = self.peek_at(length);
        }
        if length > 0 {
            chunks.push_str(&self.prefix(length));
            self.forward(length);
        }
        if chunks.is_empty() {
            return Err(err(
                Some(&format!("while parsing a {name}")),
                &format!("expected URI, but found {}", r(ch)),
            ));
        }
        Ok(chunks)
    }

    fn scan_uri_escapes(&mut self, name: &str) -> Result<String, LoadError> {
        let ctx = format!("while scanning a {name}");
        let mut codes = Vec::new();
        while self.peek() == '%' {
            self.forward(1);
            for k in 0..2 {
                if !self.peek_at(k).is_ascii_hexdigit() {
                    return Err(err(
                        Some(&ctx),
                        &format!(
                            "expected URI escape sequence of 2 hexadecimal numbers, but found {}",
                            r(self.peek_at(k))
                        ),
                    ));
                }
            }
            codes.push(u8::from_str_radix(&self.prefix(2), 16).unwrap_or(0));
            self.forward(2);
        }
        String::from_utf8(codes).map_err(|_| err(Some(&ctx), ""))
    }

    fn scan_line_break(&mut self) -> String {
        let ch = self.peek();
        if "\r\n\u{85}".contains(ch) {
            if self.prefix(2) == "\r\n" {
                self.forward(2);
            } else {
                self.forward(1);
            }
            return "\n".into();
        } else if ch == '\u{2028}' || ch == '\u{2029}' {
            self.forward(1);
            return ch.to_string();
        }
        String::new()
    }
}
