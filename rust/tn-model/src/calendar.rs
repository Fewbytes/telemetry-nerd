//! Calendar cadences (month, quarter, year): steps no fixed millisecond count holds, since months
//! are 28-31 days long (port of `model/calendar.py`). Times are UTC.

use crate::error::{Result, ValueError};
use crate::pyjson::repr_str;
use crate::time::{civil_from_days, days_from_civil};

const DAY_MS: i64 = 86_400_000;

/// A calendar cadence (1mo, 1q, 1y).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CalendarStep {
    pub months: i64,
    pub label: String,
}

const CALENDAR_LABELS: [(i64, &str); 3] = [(1, "1mo"), (3, "1q"), (12, "1y")];

/// The cadence named `label` (1mo, 1q, 1y); ValueError for any other.
pub fn calendar_step_of_label(label: &str) -> Result<CalendarStep> {
    for (months, known) in CALENDAR_LABELS {
        if known == label {
            return Ok(CalendarStep {
                months,
                label: label.to_string(),
            });
        }
    }
    Err(ValueError::new(format!(
        "no calendar cadence {}; expected one of ['1mo', '1q', '1y']",
        repr_str(label)
    )))
}

/// (year, month, day, ms of day) of an epoch-ms instant.
fn civil(ms: i64) -> (i64, i64, i64, i64) {
    let (y, m, d) = civil_from_days(ms.div_euclid(DAY_MS));
    (y, m, d, ms.rem_euclid(DAY_MS))
}

fn month_index(ms: i64) -> i64 {
    let (y, m, _, _) = civil(ms);
    y * 12 + m
}

fn gcd(a: i64, b: i64) -> i64 {
    let (mut a, mut b) = (a.abs(), b.abs());
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// The calendar cadence the timestamps follow, or None: every stamp on the same day of month
/// (at most the 28th) and time of day, the months between them sharing a step of 1, 3 or 12.
pub fn calendar_step(all_ts: &[i64]) -> Option<CalendarStep> {
    let mut ts = all_ts.to_vec();
    ts.sort();
    ts.dedup();
    if ts.len() < 2 {
        return None;
    }
    let (_, _, d0, t0) = civil(ts[0]);
    if d0 > 28 {
        return None;
    }
    if ts.iter().any(|&t| {
        let (_, _, d, tod) = civil(t);
        (d, tod) != (d0, t0)
    }) {
        return None;
    }
    let m0 = month_index(ts[0]);
    let months = ts.iter().map(|&t| month_index(t) - m0).fold(0, gcd);
    CALENDAR_LABELS
        .iter()
        .find(|(m, _)| *m == months)
        .map(|(m, l)| CalendarStep {
            months: *m,
            label: l.to_string(),
        })
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

/// Every calendar step from `start_ms` to `end_ms`, both included, as epoch ms (the day of month
/// and time of day of `start_ms`). Python's `datetime.replace` errors where that day does not
/// exist in a month.
pub fn calendar_slots(start_ms: i64, end_ms: i64, step: &CalendarStep) -> Result<Vec<i64>> {
    let (_, _, day, tod) = civil(start_ms);
    let first = month_index(start_ms);
    let last = month_index(end_ms);
    let mut out = Vec::new();
    let mut k = 0;
    while k < last - first + 1 {
        let month = first - 1 + k;
        let (year, mon) = (month.div_euclid(12), month.rem_euclid(12) + 1);
        if !(1..=9999).contains(&year) {
            return Err(ValueError::new(format!(
                "year must be in 1..9999, not {year}"
            )));
        }
        let dim = days_in_month(year, mon);
        if day > dim {
            return Err(ValueError::new(format!(
                "day {day} must be in range 1..{dim} for month {mon} in year {year}"
            )));
        }
        // datetime.timestamp(): total microseconds / 10**6 (a float), then * 1000, truncated
        let us = (days_from_civil(year, mon, day) * DAY_MS + tod) * 1000;
        out.push(((us as f64 / 1e6) * 1000.0) as i64);
        k += step.months;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_and_slots() {
        let jan = 1_767_225_600_000; // 2026-01-01
        let slots = calendar_slots(
            jan,
            jan + 70 * DAY_MS,
            &calendar_step_of_label("1mo").unwrap(),
        )
        .unwrap();
        assert_eq!(slots.len(), 3);
        assert_eq!(calendar_step(&slots).unwrap().label, "1mo");
        assert!(calendar_step(&[jan]).is_none());
        assert_eq!(
            calendar_step_of_label("1w").unwrap_err().0,
            "no calendar cadence '1w'; expected one of ['1mo', '1q', '1y']"
        );
    }
}
