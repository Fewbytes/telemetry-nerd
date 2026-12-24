//! Python `re` patterns on the `regex` crate: `\s` gains the separators `\x1c`-`\x1f` that
//! Python's str patterns treat as whitespace, and `fullmatch` is an anchored pattern.

use regex::Regex;

/// `pat` with every `\s` matching what Python's `\s` matches on str.
fn translate(pat: &str) -> String {
    let mut out = String::with_capacity(pat.len() + 16);
    let mut in_class = false;
    let mut chars = pat.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let n = chars.next().unwrap_or('\\');
                if n == 's' {
                    out.push_str(if in_class {
                        r"\s\x1c-\x1f"
                    } else {
                        r"[\s\x1c-\x1f]"
                    });
                } else {
                    out.push('\\');
                    out.push(n);
                }
            }
            '[' if !in_class => {
                in_class = true;
                out.push(c);
                // a leading `]` or `^]` is literal
                if chars.peek() == Some(&'^') {
                    out.push(chars.next().unwrap_or('^'));
                }
                if chars.peek() == Some(&']') {
                    out.push_str(r"\]");
                    chars.next();
                }
            }
            ']' if in_class => {
                in_class = false;
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// `re.compile(pat)` (search/match semantics are the caller's: anchor with `\A` for `match`).
pub fn compile(pat: &str) -> Regex {
    Regex::new(&translate(pat)).expect("regex")
}

/// `re.compile(pat).fullmatch`.
pub fn full(pat: &str) -> Regex {
    Regex::new(&format!(r"\A(?:{})\z", translate(pat))).expect("regex")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_whitespace() {
        assert_eq!(translate(r"\s*a[^\s]"), r"[\s\x1c-\x1f]*a[^\s\x1c-\x1f]");
        assert_eq!(translate(r"[^\]]+"), r"[^\]]+");
        assert!(full(r"\s*x\s*").is_match("\x1c x\t"));
    }
}
