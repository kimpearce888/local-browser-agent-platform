//! Schedule math: cron/interval/webhook specs and overlap policies
//! (PSD §3.5 / M3-05, ADR-038).
//!
//! A minimal, DETERMINISTIC 5-field cron parser (`min hour dom mon dow`
//! with `*`, `*/n`, ranges `a-b`, lists `a,b,c`) plus fixed intervals
//! and webhook triggers. `next_fire` is a pure function of (spec, after)
//! — no clock reads, no hidden state — so tests and the scheduler tick
//! endpoint can both predict exactly when a schedule fires. DST is out
//! of scope by construction: everything is UTC.

use chrono::{DateTime, Datelike, Duration, Timelike, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum CronError {
    #[error("cron expression must have 5 space-separated fields, got {0}")]
    FieldCount(usize),
    #[error("cron field '{field}' (position {pos}): {reason}")]
    BadField {
        field: String,
        pos: usize,
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CronSpec {
    pub minutes: u64, // bitmask, bit m = minute m fires
    pub hours: u64,
    pub doms: u32, // bit d = day-of-month d fires (1..=31)
    pub months: u16,
    pub dows: u8, // bit w = weekday w fires (0=Sun..6=Sat)
}

const DOM_BITS: u32 = 0x7FFF_FFFE; // bits 1..=31
const MONTH_BITS: u16 = 0x1FFE; // bits 1..=12
const DOW_BITS: u8 = 0x7F; // bits 0..=6

fn parse_field(raw: &str, pos: usize, min: u64, max: u64) -> Result<u64, CronError> {
    let bad = |reason: String| CronError::BadField {
        field: raw.to_string(),
        pos,
        reason,
    };
    let mut bits: u64 = 0;
    for part in raw.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => {
                let step: u64 = s
                    .parse()
                    .map_err(|_| bad(format!("step '{s}' is not a number")))?;
                if step == 0 {
                    return Err(bad("step must be >= 1".to_string()));
                }
                (r, step)
            }
            None => (part, 1),
        };
        let (lo, hi) = if range == "*" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            let a: u64 = a
                .parse()
                .map_err(|_| bad(format!("range start '{a}' is not a number")))?;
            let b: u64 = b
                .parse()
                .map_err(|_| bad(format!("range end '{b}' is not a number")))?;
            (a, b)
        } else {
            let v: u64 = range
                .parse()
                .map_err(|_| bad(format!("value '{range}' is not a number")))?;
            (v, v)
        };
        if lo < min || hi > max || lo > hi {
            return Err(bad(format!(
                "range {lo}-{hi} outside [{min},{max}] or inverted"
            )));
        }
        for v in lo..=hi {
            if (v - min).is_multiple_of(step) {
                if v >= 64 {
                    return Err(bad(format!("value {v} exceeds bitmask capacity")));
                }
                bits |= 1u64 << v;
            }
        }
    }
    Ok(bits)
}

/// Parse a 5-field cron expression (UTC). Day-of-week uses 0=Sunday.
pub fn parse_cron(expr: &str) -> Result<CronSpec, CronError> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(CronError::FieldCount(fields.len()));
    }
    Ok(CronSpec {
        minutes: parse_field(fields[0], 0, 0, 59)?,
        hours: parse_field(fields[1], 1, 0, 23)?,
        doms: parse_field(fields[2], 2, 1, 31)? as u32,
        months: parse_field(fields[3], 3, 1, 12)? as u16,
        dows: parse_field(fields[4], 4, 0, 6)? as u8,
    })
}

fn spec_matches(spec: &CronSpec, t: &DateTime<Utc>) -> bool {
    let minute = t.minute() as u64;
    let hour = t.hour() as u64;
    let dom = t.day();
    let month = t.month() as u16;
    let dow = t.weekday().num_days_from_sunday() as u8;
    spec.minutes & (1 << minute) != 0
        && spec.hours & (1 << hour) != 0
        && spec.doms & DOM_BITS & (1 << dom) != 0
        && spec.months & MONTH_BITS & (1 << month) != 0
        && spec.dows & DOW_BITS & (1 << dow) != 0
}

/// Next fire strictly AFTER `after`, minute resolution, bounded at 366
/// days of minute scans (a schedule that never fires within a year is
/// reported as never — honest, and impossible with sane specs).
pub fn next_fire(spec: &CronSpec, after: &DateTime<Utc>) -> Option<DateTime<Utc>> {
    // Start at the next whole minute.
    let ts = after.timestamp();
    let start = ts - (ts.rem_euclid(60)) + 60;
    for offset in 0..(366u32 * 24 * 60) {
        let cand = start + i64::from(offset) * 60;
        let t: DateTime<Utc> = DateTime::from_timestamp_millis(cand * 1000)?;
        if spec_matches(spec, &t) {
            return Some(t);
        }
    }
    None
}

/// The trigger kinds a schedule can have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ScheduleSpec {
    Cron { expr: String },
    Interval { seconds: u64 },
    Webhook,
}

impl ScheduleSpec {
    /// Pure next-fire for cron and interval; webhooks never tick.
    pub fn next_after(&self, after: &DateTime<Utc>) -> Option<DateTime<Utc>> {
        match self {
            ScheduleSpec::Cron { expr } => {
                let spec = parse_cron(expr).ok()?;
                next_fire(&spec, after)
            }
            ScheduleSpec::Interval { seconds } => {
                if *seconds == 0 {
                    return None;
                }
                Some(*after + Duration::seconds((*seconds).min(i64::MAX as u64 / 2) as i64))
            }
            ScheduleSpec::Webhook => None,
        }
    }
}

/// What happens when a schedule fires while the previous execution is
/// still running (PSD §3.5 "overlap policies").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OverlapPolicy {
    /// Skip this fire; the next one is computed from the schedule.
    #[default]
    Skip,
    /// Start anyway (concurrent executions are allowed).
    Allow,
    /// Start, but behind the running one (the execution row is created
    /// in `queued` state; the worker claims it when free).
    Queue,
}

/// Predict the next `count` fire times after `after` (pure; used by
/// the API for previews and by tests as the tick oracle).
pub fn next_fire_times(
    spec: &ScheduleSpec,
    after: &DateTime<Utc>,
    count: usize,
) -> Vec<DateTime<Utc>> {
    let mut out = Vec::with_capacity(count);
    let mut cursor = *after;
    for _ in 0..count {
        match spec.next_after(&cursor) {
            Some(t) => {
                out.push(t);
                cursor = t;
            }
            None => break,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDateTime, TimeZone};

    fn utc(s: &str) -> DateTime<Utc> {
        // "2026-03-10T09:15:30Z" style.
        let naive = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%SZ").expect("ts");
        Utc.from_utc_datetime(&naive)
    }

    #[test]
    fn parser_accepts_the_full_grammar_and_rejects_junk() {
        let spec = parse_cron("*/15 0-23/6 1,15 * 1-5").expect("parse");
        assert_eq!(spec.minutes.count_ones(), 4); // 0,15,30,45
        assert_eq!(spec.hours.count_ones(), 4); // 0,6,12,18
        assert_eq!(spec.doms.count_ones(), 2);
        assert_eq!(spec.months.count_ones(), 12);
        assert_eq!(spec.dows.count_ones(), 5);

        for junk in [
            "* * * *",     // 4 fields
            "* * * * * *", // 6 fields
            "60 * * * *",  // minute out of range
            "* 24 * * *",  // hour out of range
            "*/0 * * * *", // zero step
            "5-1 * * * *", // inverted range
            "a * * * *",   // not a number
        ] {
            assert!(parse_cron(junk).is_err(), "{junk} must not parse");
        }
    }

    #[test]
    fn next_fire_is_exact_and_strictly_after() {
        // Every 10 minutes.
        let spec = parse_cron("*/10 * * * *").expect("parse");
        let t = next_fire(&spec, &utc("2026-03-10T09:07:31Z")).expect("next");
        assert_eq!(
            t.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            "2026-03-10T09:10:00Z"
        );
        // Strictly after: 09:10 itself is NOT a next for 09:10:00.
        let t = next_fire(&spec, &utc("2026-03-10T09:10:00Z")).expect("next");
        assert_eq!(t.format("%H:%M").to_string(), "09:20");

        // Day-of-month + month narrowing.
        let spec = parse_cron("0 0 1 2 *").expect("parse"); // Feb 1 00:00
        let t = next_fire(&spec, &utc("2026-01-15T00:00:00Z")).expect("next");
        assert_eq!(t.format("%m-%d").to_string(), "02-01");
        // After Feb 1 00:00 → next YEAR.
        let t = next_fire(&spec, &utc("2026-02-01T00:00:00Z")).expect("next");
        assert_eq!(t.format("%Y-%m-%d").to_string(), "2027-02-01");

        // Weekday filter: Mon-Fri 09:00; Sat 2026-03-14 → Mon 03-16.
        let spec = parse_cron("0 9 * * 1-5").expect("parse");
        let t = next_fire(&spec, &utc("2026-03-14T12:00:00Z")).expect("next");
        assert_eq!(t.format("%Y-%m-%d").to_string(), "2026-03-16");
    }

    #[test]
    fn interval_and_webhook_semantics() {
        let interval = ScheduleSpec::Interval { seconds: 300 };
        let t = interval
            .next_after(&utc("2026-03-10T09:00:00Z"))
            .expect("next");
        assert_eq!(t.format("%H:%M").to_string(), "09:05");
        // Zero interval never fires (infinite loop guard).
        assert!(ScheduleSpec::Interval { seconds: 0 }
            .next_after(&utc("2026-03-10T09:00:00Z"))
            .is_none());
        // Webhooks are pulled, not scheduled.
        assert!(ScheduleSpec::Webhook
            .next_after(&utc("2026-03-10T09:00:00Z"))
            .is_none());
    }

    #[test]
    fn next_fire_times_walks_forward_without_overlapping() {
        let spec = ScheduleSpec::Cron {
            expr: "*/20 * * * *".to_string(),
        };
        let times = next_fire_times(&spec, &utc("2026-03-10T09:01:00Z"), 4);
        let rendered: Vec<String> = times
            .iter()
            .map(|t| t.format("%H:%M").to_string())
            .collect();
        assert_eq!(rendered, vec!["09:20", "09:40", "10:00", "10:20"]);
        // A never-firing spec yields an empty list, not a hang.
        let never = ScheduleSpec::Cron {
            expr: "0 0 31 2 *".to_string(), // Feb 31
        };
        assert!(next_fire_times(&never, &utc("2026-03-10T09:01:00Z"), 3).is_empty());
    }
}
