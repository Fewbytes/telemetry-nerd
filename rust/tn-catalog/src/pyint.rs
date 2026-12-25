//! Python's `int`, as far as the YAML and JSON readers need it: arbitrary precision, `int(s,
//! base)` and `float(s)` with their acceptance rules and error texts, `str()` with its 4300-digit
//! limit, and `float(int)`.

use std::cmp::Ordering;
use std::sync::LazyLock;

use regex::Regex;

use crate::context::py_space;

/// `sys.get_int_max_str_digits()`
pub const MAX_STR_DIGITS: usize = 4300;

/// An arbitrary-precision integer: sign and magnitude (little-endian base 2^32 limbs, no
/// trailing zero limbs; zero has no limbs and is never negative).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PyInt {
    neg: bool,
    mag: Vec<u32>,
}

fn trim(mag: &mut Vec<u32>) {
    while mag.last() == Some(&0) {
        mag.pop();
    }
}

fn cmp_mag(a: &[u32], b: &[u32]) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.iter().rev().cmp(b.iter().rev()))
}

fn add_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len().max(b.len()) + 1);
    let mut carry = 0u64;
    for i in 0..a.len().max(b.len()) {
        let s = u64::from(*a.get(i).unwrap_or(&0)) + u64::from(*b.get(i).unwrap_or(&0)) + carry;
        out.push(s as u32);
        carry = s >> 32;
    }
    if carry > 0 {
        out.push(carry as u32);
    }
    out
}

/// `a - b` for `a >= b`.
fn sub_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len());
    let mut borrow = 0i64;
    for (i, x) in a.iter().enumerate() {
        let mut d = i64::from(*x) - i64::from(*b.get(i).unwrap_or(&0)) - borrow;
        borrow = 0;
        if d < 0 {
            d += 1 << 32;
            borrow = 1;
        }
        out.push(d as u32);
    }
    trim(&mut out);
    out
}

fn mul_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
    if a.is_empty() || b.is_empty() {
        return vec![];
    }
    let mut out = vec![0u32; a.len() + b.len()];
    for (i, &x) in a.iter().enumerate() {
        let mut carry = 0u64;
        for (j, &y) in b.iter().enumerate() {
            let t = u64::from(x) * u64::from(y) + u64::from(out[i + j]) + carry;
            out[i + j] = t as u32;
            carry = t >> 32;
        }
        let mut k = i + b.len();
        while carry > 0 {
            let t = u64::from(out[k]) + carry;
            out[k] = t as u32;
            carry = t >> 32;
            k += 1;
        }
    }
    trim(&mut out);
    out
}

impl PyInt {
    pub fn zero() -> PyInt {
        PyInt {
            neg: false,
            mag: vec![],
        }
    }

    pub fn from_i64(v: i64) -> PyInt {
        let u = v.unsigned_abs();
        let mut mag = vec![u as u32, (u >> 32) as u32];
        trim(&mut mag);
        PyInt {
            neg: v < 0 && u != 0,
            mag,
        }
    }

    pub fn is_zero(&self) -> bool {
        self.mag.is_empty()
    }

    pub fn is_negative(&self) -> bool {
        self.neg
    }

    pub fn negated(mut self) -> PyInt {
        if !self.is_zero() {
            self.neg = !self.neg;
        }
        self
    }

    fn mul_add_small(&mut self, m: u32, a: u32) {
        let mut carry = u64::from(a);
        for limb in &mut self.mag {
            let t = u64::from(*limb) * u64::from(m) + carry;
            *limb = t as u32;
            carry = t >> 32;
        }
        if carry > 0 {
            self.mag.push(carry as u32);
        }
    }

    pub fn add(&self, o: &PyInt) -> PyInt {
        if self.neg == o.neg {
            let mut mag = add_mag(&self.mag, &o.mag);
            trim(&mut mag);
            return PyInt { neg: self.neg, mag };
        }
        match cmp_mag(&self.mag, &o.mag) {
            Ordering::Equal => PyInt::zero(),
            Ordering::Greater => PyInt {
                neg: self.neg,
                mag: sub_mag(&self.mag, &o.mag),
            },
            Ordering::Less => PyInt {
                neg: o.neg,
                mag: sub_mag(&o.mag, &self.mag),
            },
        }
    }

    pub fn mul(&self, o: &PyInt) -> PyInt {
        let mag = mul_mag(&self.mag, &o.mag);
        PyInt {
            neg: !mag.is_empty() && self.neg != o.neg,
            mag,
        }
    }

    pub fn bit_len(&self) -> usize {
        match self.mag.last() {
            None => 0,
            Some(top) => (self.mag.len() - 1) * 32 + (32 - top.leading_zeros() as usize),
        }
    }

    /// The decimal digits of the magnitude.
    fn decimal_mag(&self) -> String {
        if self.mag.is_empty() {
            return "0".into();
        }
        let mut mag = self.mag.clone();
        let mut chunks: Vec<u32> = Vec::new();
        while !mag.is_empty() {
            let mut rem = 0u64;
            for limb in mag.iter_mut().rev() {
                let cur = (rem << 32) | u64::from(*limb);
                *limb = (cur / 1_000_000_000) as u32;
                rem = cur % 1_000_000_000;
            }
            trim(&mut mag);
            chunks.push(rem as u32);
        }
        let mut s = chunks.last().unwrap().to_string();
        for c in chunks.iter().rev().skip(1) {
            s.push_str(&format!("{c:09}"));
        }
        s
    }

    /// `str(i)`; Err(ValueError text) past `sys.get_int_max_str_digits()`.
    pub fn to_str(&self) -> Result<String, String> {
        const TOO_MANY: &str = "Exceeds the limit (4300 digits) for integer string conversion; use \
                                sys.set_int_max_str_digits() to increase the limit";
        if self.bit_len() > 14_300 {
            return Err(TOO_MANY.into());
        }
        let d = self.decimal_mag();
        if d.len() > MAX_STR_DIGITS {
            return Err(TOO_MANY.into());
        }
        Ok(if self.neg { format!("-{d}") } else { d })
    }

    /// `float(i)`; None where Python raises OverflowError ("int too large to convert to float").
    pub fn to_f64(&self) -> Option<f64> {
        if self.bit_len() > 1100 {
            return None;
        }
        let v: f64 = self.decimal_mag().parse().ok()?;
        if v.is_infinite() {
            return None;
        }
        Some(if self.neg { -v } else { v })
    }

    /// As an i64, where it fits.
    pub fn to_i64(&self) -> Option<i64> {
        if self.mag.len() > 2 {
            return None;
        }
        let u = u64::from(*self.mag.first().unwrap_or(&0)) | (u64::from(*self.mag.get(1).unwrap_or(&0)) << 32);
        if self.neg {
            (u <= 1u64 << 63).then(|| (u as i64).wrapping_neg())
        } else {
            i64::try_from(u).ok()
        }
    }

    pub fn cmp_zero(&self) -> Ordering {
        if self.is_zero() {
            Ordering::Equal
        } else if self.neg {
            Ordering::Less
        } else {
            Ordering::Greater
        }
    }
}

// Python's digit and space classes ---------------------------------------------------------

static ND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{Nd}$").unwrap());

fn is_nd(c: char) -> bool {
    let mut b = [0u8; 4];
    ND.is_match(c.encode_utf8(&mut b))
}

/// `unicodedata.decimal(c)`: the value of a decimal digit (Unicode `Nd`), which comes in runs of
/// ten from 0 to 9.
pub fn decimal_value(c: char) -> Option<u32> {
    if c.is_ascii_digit() {
        return Some(c as u32 - '0' as u32);
    }
    if c.is_ascii() || !is_nd(c) {
        return None;
    }
    let mut n = c as u32;
    let mut run = 0;
    while let Some(p) = n.checked_sub(1).and_then(char::from_u32) {
        if !is_nd(p) {
            break;
        }
        run += 1;
        n -= 1;
    }
    Some(run % 10)
}

/// `_PyUnicode_TransformDecimalAndSpaceToASCII`: decimal digits to ASCII, spaces to ' ', any
/// other non-ASCII character to '?' (which no number accepts).
fn to_ascii_number(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii() {
                c
            } else if py_space(c) {
                ' '
            } else if let Some(d) = decimal_value(c) {
                char::from_digit(d, 10).unwrap()
            } else {
                '?'
            }
        })
        .collect()
}

fn ascii_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// `%.200R`: a repr cut to 200 characters.
fn repr200(s: &str) -> String {
    tn_model::pyjson::repr_str(s).chars().take(200).collect()
}

/// `int(s, base)` (base 2, 8, 10 or 16); Err(ValueError text).
pub fn int_from_str(s: &str, base: u32) -> Result<PyInt, String> {
    let bad = || format!("invalid literal for int() with base {base}: {}", repr200(s));
    let a = to_ascii_number(s);
    let t = a.trim_matches(ascii_space);
    let (neg, mut body) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let b = body.as_bytes();
    if b.len() >= 2 && b[0] == b'0' && matches!((base, b[1]), (16, b'x' | b'X') | (8, b'o' | b'O') | (2, b'b' | b'B')) {
        body = &body[2..];
        if let Some(rest) = body.strip_prefix('_') {
            body = rest;
        }
    }
    if body.starts_with('_') || body.is_empty() || body.ends_with('_') || body.contains("__") {
        return Err(bad());
    }
    let mut digits = 0usize;
    for c in body.chars() {
        if c == '_' {
            continue;
        }
        match c.to_digit(base) {
            Some(_) => digits += 1,
            None => return Err(bad()),
        }
    }
    if base == 10 && digits > MAX_STR_DIGITS {
        return Err(format!(
            "Exceeds the limit ({MAX_STR_DIGITS} digits) for integer string conversion: value has {digits} digits; \
             use sys.set_int_max_str_digits() to increase the limit"
        ));
    }
    let mut v = PyInt::zero();
    if base == 10 {
        for c in body.chars().filter(|c| *c != '_') {
            v.mul_add_small(10, c.to_digit(10).unwrap());
        }
    } else {
        // a power-of-two base: shift the bits in (linear, as Python does)
        let bits = base.trailing_zeros() as usize;
        let ds: Vec<u32> = body
            .chars()
            .filter(|c| *c != '_')
            .map(|c| c.to_digit(base).unwrap())
            .collect();
        let mut mag = vec![0u32; (ds.len() * bits).div_ceil(32) + 1];
        for (i, d) in ds.iter().rev().enumerate() {
            let at = i * bits;
            let (w, o) = (at / 32, at % 32);
            let x = u64::from(*d) << o;
            mag[w] |= x as u32;
            if o + bits > 32 {
                mag[w + 1] |= (x >> 32) as u32;
            }
        }
        trim(&mut mag);
        v = PyInt { neg: false, mag };
    }
    Ok(if neg { v.negated() } else { v })
}

/// `float(s)`; Err(ValueError text).
pub fn float_from_str(s: &str) -> Result<f64, String> {
    let bad = || format!("could not convert string to float: {}", tn_model::pyjson::repr_str(s));
    let a = to_ascii_number(s);
    let t = a.trim_matches(ascii_space);
    let (sign, body) = match t.as_bytes().first() {
        Some(b'-') => (-1.0, &t[1..]),
        Some(b'+') => (1.0, &t[1..]),
        _ => (1.0, t),
    };
    let lower = body.to_ascii_lowercase();
    if lower == "inf" || lower == "infinity" {
        return Ok(sign * f64::INFINITY);
    }
    if lower == "nan" {
        return Ok(f64::NAN);
    }
    // digits [. digits] [e [sign] digits], at least one mantissa digit, underscores between digits
    let b = body.as_bytes();
    let mut i = 0;
    let mut mant = 0;
    let mut clean = String::new();
    let digits = |i: &mut usize, clean: &mut String| -> Result<usize, ()> {
        let mut n = 0;
        while *i < b.len() {
            match b[*i] {
                c @ b'0'..=b'9' => {
                    clean.push(c as char);
                    n += 1;
                    *i += 1;
                }
                b'_' if n > 0 && b.get(*i + 1).is_some_and(u8::is_ascii_digit) => *i += 1,
                _ => break,
            }
        }
        Ok(n)
    };
    mant += digits(&mut i, &mut clean).map_err(|_| bad())?;
    if b.get(i) == Some(&b'.') {
        clean.push('.');
        i += 1;
        mant += digits(&mut i, &mut clean).map_err(|_| bad())?;
    }
    if mant == 0 {
        return Err(bad());
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        clean.push('e');
        i += 1;
        if let Some(&c @ (b'+' | b'-')) = b.get(i) {
            clean.push(c as char);
            i += 1;
        }
        if digits(&mut i, &mut clean).map_err(|_| bad())? == 0 {
            return Err(bad());
        }
    }
    if i != b.len() {
        return Err(bad());
    }
    let v: f64 = clean.parse().map_err(|_| bad())?;
    Ok(sign * v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ints_as_python_reads_them() {
        let s = |x: &str, b| int_from_str(x, b).map(|v| v.to_str().unwrap());
        assert_eq!(s(" 12 ", 10), Ok("12".into()));
        assert_eq!(s("0x1f", 16), Ok("31".into()));
        assert_eq!(s("-0o17", 8), Ok("-15".into()));
        assert_eq!(s("١٢", 10), Ok("12".into()));
        assert_eq!(s("", 2), Err("invalid literal for int() with base 2: ''".into()));
        assert_eq!(s("0x", 16), Err("invalid literal for int() with base 16: '0x'".into()));
        assert_eq!(
            s("ffffffffffffffffffffffffffffffff", 16),
            Ok("340282366920938463463374607431768211455".into())
        );
        let big = int_from_str("123456789012345678901234567890", 10).unwrap();
        assert_eq!(
            big.mul(&big).to_str().unwrap(),
            "15241578753238836750495351562536198787501905199875019052100"
        );
        assert_eq!(PyInt::from_i64(-5).add(&PyInt::from_i64(3)).to_str().unwrap(), "-2");
        assert_eq!(int_from_str("1e400", 10).ok(), None);
        assert!(int_from_str(&"9".repeat(400), 10).unwrap().to_f64().is_none());
    }

    #[test]
    fn floats_as_python_reads_them() {
        assert_eq!(float_from_str("1."), Ok(1.0));
        assert_eq!(float_from_str(" .5e+1 "), Ok(5.0));
        assert_eq!(float_from_str("-InFiNiTy"), Ok(f64::NEG_INFINITY));
        assert_eq!(
            float_from_str("."),
            Err("could not convert string to float: '.'".into())
        );
        assert_eq!(
            float_from_str("1e"),
            Err("could not convert string to float: '1e'".into())
        );
        assert_eq!(float_from_str("١.٥"), Ok(1.5));
    }
}
