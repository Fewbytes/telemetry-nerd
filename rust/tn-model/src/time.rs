//! Time primitives (port of `model/time.py`): durations, `now-<d>`, epoch ms, ISO-8601 with a
//! timezone, and `iso()` as Python's `isoformat(timespec="seconds")` prints it.

use crate::error::{Result, ValueError};
use crate::pyjson::repr_str;

const UNITS: [(&str, i64); 6] = [
    ("ms", 1),
    ("s", 1_000),
    ("m", 60_000),
    ("h", 3_600_000),
    ("d", 86_400_000),
    ("w", 604_800_000),
];

/// `15s`, `5m`, and compound forms such as `1h30m`.
pub fn parse_duration(text: &str) -> Result<i64> {
    let value = text.trim();
    let bad = || {
        ValueError::new(format!(
            "invalid duration {}; use e.g. 15s, 5m, 1h, 1h30m, 2d",
            repr_str(text)
        ))
    };
    let b = value.as_bytes();
    if b.is_empty() {
        return Err(bad());
    }
    let (mut i, mut total) = (0usize, 0i64);
    while i < b.len() {
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return Err(bad());
        }
        let n: i64 = value[start..i].parse().map_err(|_| bad())?;
        let unit = if value[i..].starts_with("ms") {
            "ms"
        } else {
            match b.get(i) {
                Some(b's') => "s",
                Some(b'm') => "m",
                Some(b'h') => "h",
                Some(b'd') => "d",
                Some(b'w') => "w",
                _ => return Err(bad()),
            }
        };
        i += unit.len();
        let size = UNITS.iter().find(|(u, _)| *u == unit).map(|(_, s)| *s).unwrap_or(1);
        total += n * size;
    }
    Ok(total)
}

/// Python `round(x)`: half to even.
pub fn round_half_even(x: f64) -> f64 {
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 {
        2.0 * (x / 2.0).round()
    } else {
        r
    }
}

pub fn format_duration(ms: i64) -> String {
    for unit in ["w", "d", "h", "m", "s"] {
        let size = UNITS.iter().find(|(u, _)| *u == unit).map(|(_, s)| *s).unwrap_or(1);
        if ms >= size && ms % size == 0 {
            return format!("{}{unit}", ms / size);
        }
    }
    format!("{ms}ms")
}

/// `now`, `now-<duration>`, epoch milliseconds, or ISO-8601 with timezone.
pub fn parse_time(text: &str, now_ms: i64) -> Result<i64> {
    let value = text.trim();
    if value == "now" {
        return Ok(now_ms);
    }
    if let Some(d) = value.strip_prefix("now-") {
        return Ok(now_ms - parse_duration(d)?);
    }
    if !value.is_empty() && value.chars().all(|c| c.is_ascii_digit()) {
        return value
            .parse()
            .map_err(|_| ValueError::new(format!("invalid time {}", repr_str(text))));
    }
    parse_iso_time(value)
}

pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn digits(s: &str, n: usize) -> Option<i64> {
    if s.len() == n && s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

/// `datetime.fromisoformat` for the forms a caller sends (`YYYY-MM-DD[T| ]HH:MM[:SS[.f+]]`
/// with `Z` or `±HH:MM[:SS]`). A zoneless stamp is refused as Python refuses it.
pub fn parse_iso_time(text: &str) -> Result<i64> {
    let t = text.trim();
    let invalid = || ValueError::new(format!("Invalid isoformat string: {}", repr_str(t)));
    if t.len() < 10 {
        return Err(invalid());
    }
    let (date, rest) = t.split_at(10);
    let dp: Vec<&str> = date.split('-').collect();
    if dp.len() != 3 {
        return Err(invalid());
    }
    let (y, mo, d) = (
        digits(dp[0], 4).ok_or_else(invalid)?,
        digits(dp[1], 2).ok_or_else(invalid)?,
        digits(dp[2], 2).ok_or_else(invalid)?,
    );
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return Err(invalid());
    }
    let mut ms_of_day = 0i64;
    let mut tz: Option<i64> = None;
    if !rest.is_empty() {
        let rest = rest.strip_prefix(['T', ' ']).ok_or_else(invalid)?;
        // split off the zone
        let (clock, zone) = match rest.find(['Z', 'z', '+', '-']) {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        let (hms, frac) = match clock.split_once(['.', ',']) {
            Some((a, b)) => (a, Some(b)),
            None => (clock, None),
        };
        let parts: Vec<&str> = hms.split(':').collect();
        let h = digits(parts.first().copied().unwrap_or(""), 2).ok_or_else(invalid)?;
        let mi = match parts.get(1) {
            Some(p) => digits(p, 2).ok_or_else(invalid)?,
            None => 0,
        };
        let s = match parts.get(2) {
            Some(p) => digits(p, 2).ok_or_else(invalid)?,
            None => 0,
        };
        if parts.len() > 3 || h > 23 || mi > 59 || s > 59 {
            return Err(invalid());
        }
        let mut frac_ms = 0i64;
        if let Some(f) = frac {
            if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            let f3: String = f.chars().chain("000".chars()).take(3).collect();
            frac_ms = f3.parse().map_err(|_| invalid())?;
        }
        ms_of_day = ((h * 60 + mi) * 60 + s) * 1000 + frac_ms;
        if !zone.is_empty() {
            if zone.eq_ignore_ascii_case("z") {
                tz = Some(0);
            } else {
                let sign = if zone.starts_with('-') { -1 } else { 1 };
                let zp: Vec<&str> = zone[1..].split(':').collect();
                let zh = digits(zp.first().copied().unwrap_or(""), 2).ok_or_else(invalid)?;
                let zm = match zp.get(1) {
                    Some(p) => digits(p, 2).ok_or_else(invalid)?,
                    None => 0,
                };
                tz = Some(sign * (zh * 60 + zm) * 60_000);
            }
        }
    }
    let Some(offset) = tz else {
        return Err(ValueError::new(format!(
            "timestamp {} must include a timezone, e.g. +00:00",
            repr_str(text)
        )));
    };
    Ok(days_from_civil(y, mo, d) * 86_400_000 + ms_of_day - offset)
}

/// `datetime.fromtimestamp(ms / 1000, UTC).isoformat(timespec="seconds")`.
pub fn iso(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, sod) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}+00:00",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

/// `iso()` with `Z` for `+00:00`.
pub fn iso_z(ms: i64) -> String {
    iso(ms).replace("+00:00", "Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_times() {
        assert_eq!(parse_duration("1h30m").unwrap(), 5_400_000);
        assert_eq!(parse_duration("250ms").unwrap(), 250);
        assert!(parse_duration("1x").is_err());
        assert_eq!(format_duration(3_600_000), "1h");
        assert_eq!(format_duration(90_000), "90s");
        assert_eq!(parse_time("now-2h", 10_000_000).unwrap(), 10_000_000 - 7_200_000);
        assert_eq!(parse_time("2026-01-04T20:00:00Z", 0).unwrap(), 1_767_556_800_000);
        assert_eq!(parse_time("2026-01-04T21:00:00+01:00", 0).unwrap(), 1_767_556_800_000);
        assert!(parse_time("2026-01-04T20:00:00", 0).is_err());
        assert_eq!(iso(1_767_571_200_000), "2026-01-05T00:00:00+00:00");
        assert_eq!(iso_z(1_767_556_800_500), "2026-01-04T20:00:00Z");
    }
}

/// A closed-open time range (`model/time.py TimeRange`): `end_ms > start_ms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TimeRange {
    pub start_ms: i64,
    pub end_ms: i64,
}

impl TimeRange {
    pub fn new(start_ms: i64, end_ms: i64) -> Result<TimeRange> {
        if end_ms <= start_ms {
            return Err(ValueError::new(format!(
                "time range end ({end_ms}) must be after start ({start_ms})"
            )));
        }
        Ok(TimeRange { start_ms, end_ms })
    }

    /// Expand outward to multiples of step.
    pub fn align(&self, step_ms: i64) -> TimeRange {
        let start = self.start_ms.div_euclid(step_ms) * step_ms;
        let end = -((-self.end_ms).div_euclid(step_ms)) * step_ms;
        TimeRange {
            start_ms: start,
            end_ms: end,
        }
    }
}
