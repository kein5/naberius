use serde::Serialize;
use std::collections::BTreeSet;

/// Return only the OSC shape decision. No caption bytes leave the parser.
pub fn valid_caption(mut packet: &[u8]) -> bool {
    fn string<'a>(bytes: &mut &'a [u8]) -> Option<&'a str> {
        let end = bytes.iter().position(|b| *b == 0)?;
        let aligned = (end + 1).next_multiple_of(4);
        let value = std::str::from_utf8(&bytes[..end]).ok()?;
        if bytes.get(end..aligned)?.iter().any(|&b| b != 0) {
            return None;
        }
        *bytes = &bytes[aligned..];
        Some(value)
    }
    packet.len() <= 65507
        && string(&mut packet) == Some("/chatbox/input")
        && matches!(string(&mut packet), Some(",sTT" | ",sTF"))
        && string(&mut packet).is_some_and(|s| !s.is_empty())
        && packet.is_empty()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Fault,
    Ambiguous,
    Delivered,
    Timeout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Completion {
    Unsupported,
    Complete,
    Timeout,
    Unknown,
}

#[derive(Debug, Serialize)]
pub struct Trial {
    pub status: Status,
    pub first_ms: Option<f64>,
    pub complete_ms: Option<f64>,
    pub completion_status: Completion,
    pub warmup: bool,
}

pub struct Observation {
    start_ns: i64,
    end_ns: i64,
    deadline_ns: i64,
    total: Option<u16>,
    seen: BTreeSet<u16>,
    first: Option<i64>,
    complete: Option<i64>,
    pub ambiguous: bool,
    pub fault: bool,
}
impl Observation {
    pub fn start(start_ns: i64, end_ns: i64, deadline_ns: i64, total: Option<u16>) -> Option<Self> {
        if start_ns > end_ns || end_ns > deadline_ns || total == Some(0) {
            return None;
        }
        Some(Self {
            start_ns,
            end_ns,
            deadline_ns,
            total,
            seen: BTreeSet::new(),
            first: None,
            complete: None,
            ambiguous: false,
            fault: false,
        })
    }
    /// Call in receive order after sender and packet validation. Fragment IDs are one-based.
    pub fn receive(&mut self, at: i64, fragment: Option<u16>) -> bool {
        if !(self.start_ns..=self.deadline_ns).contains(&at) {
            return false;
        }
        if let Some(total) = self.total {
            let Some(id) = fragment.filter(|n| (1..=total).contains(n)) else {
                return false;
            };
            if !self.seen.insert(id) {
                return false;
            }
            if self.seen.len() == total as usize {
                self.complete = Some(at);
            }
        }
        self.first.get_or_insert(at);
        true
    }
    pub fn finish(self, warmup: bool, clock_valid: bool) -> Trial {
        let status = if self.fault {
            Status::Fault
        } else if self.ambiguous {
            Status::Ambiguous
        } else if self.first.is_some() {
            Status::Delivered
        } else {
            Status::Timeout
        };
        let latency = |t: Option<i64>| {
            t.filter(|_| clock_valid && status == Status::Delivered)
                .map(|t| (i128::from(t) - i128::from(self.end_ns)) as f64 / 1e6)
        };
        let completion_status = if self.total.is_none() {
            Completion::Unsupported
        } else if matches!(status, Status::Fault | Status::Ambiguous) {
            Completion::Unknown
        } else if self.complete.is_some() {
            Completion::Complete
        } else {
            Completion::Timeout
        };
        Trial {
            status,
            first_ms: latency(self.first),
            complete_ms: latency(self.complete),
            completion_status,
            warmup,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Distribution {
    pub n: usize,
    pub p50: Option<f64>,
    pub p95: Option<f64>,
}
impl Distribution {
    pub fn new(mut values: Vec<f64>) -> Self {
        values.sort_by(f64::total_cmp);
        let n = values.len();
        let rank = |p: usize| values.get((p * n).div_ceil(100).checked_sub(1)?).copied();
        Self {
            n,
            p50: rank(50),
            p95: rank(95),
        }
    }
}
#[derive(Debug, Serialize)]
pub struct Summary {
    pub started: usize,
    pub warmups: usize,
    pub delivered: usize,
    pub timeout: usize,
    pub ambiguous: usize,
    pub fault: usize,
    pub delivery_rate: Option<f64>,
    pub completion_rate: Option<f64>,
    pub early: usize,
    pub first_ms: Distribution,
    pub complete_ms: Distribution,
}
pub fn summarize(trials: &[Trial]) -> Summary {
    let main = trials.iter().filter(|t| !t.warmup);
    let started = main.clone().count();
    let count = |status| main.clone().filter(|t| t.status == status).count();
    let delivered = count(Status::Delivered);
    let supported = main
        .clone()
        .filter(|t| t.completion_status != Completion::Unsupported)
        .count();
    let complete = main
        .clone()
        .filter(|t| t.completion_status == Completion::Complete)
        .count();
    Summary {
        started,
        warmups: trials.len() - started,
        delivered,
        timeout: count(Status::Timeout),
        ambiguous: count(Status::Ambiguous),
        fault: count(Status::Fault),
        delivery_rate: (started > 0).then(|| delivered as f64 / started as f64),
        completion_rate: (supported > 0).then(|| complete as f64 / supported as f64),
        early: main
            .clone()
            .filter(|t| t.first_ms.is_some_and(|v| v < 0.))
            .count(),
        first_ms: Distribution::new(main.clone().filter_map(|t| t.first_ms).collect()),
        complete_ms: Distribution::new(main.filter_map(|t| t.complete_ms).collect()),
    }
}

/// Paired incremental error only. Clock correspondence must be established independently.
pub fn incremental_error_ns(pairs: &[(i64, i64)], delay_ns: i64) -> Distribution {
    Distribution::new(
        pairs
            .iter()
            .map(|&(base, delayed)| {
                (i128::from(delayed) - i128::from(base) - i128::from(delay_ns)).abs() as f64
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    const MS: i64 = 1_000_000;
    fn trial(total: Option<u16>) -> Observation {
        Observation::start(0, 100 * MS, 600 * MS, total).unwrap()
    }
    #[test]
    fn split_duplicate_and_late() {
        let mut t = trial(Some(2));
        assert!(t.receive(220 * MS, Some(1)));
        assert!(!t.receive(230 * MS, Some(1)));
        assert!(t.receive(560 * MS, Some(2)));
        let row = t.finish(false, true);
        assert_eq!((row.first_ms, row.complete_ms), (Some(120.), Some(460.)));
        let mut t = trial(Some(2));
        t.receive(99 * MS, Some(1));
        assert!(!t.receive(601 * MS, Some(2)));
        let row = t.finish(false, true);
        assert_eq!(row.completion_status, Completion::Timeout);
        assert_eq!(row.first_ms, Some(-1.));
    }
    #[test]
    fn seven_of_twenty() {
        let rows: Vec<_> = (0..20)
            .map(|i| {
                let mut t = trial(None);
                if i < 7 {
                    t.receive((99 + i) * MS, None);
                }
                t.finish(false, true)
            })
            .collect();
        let s = summarize(&rows);
        assert_eq!(
            (s.delivered, s.timeout, s.delivery_rate),
            (7, 13, Some(0.35))
        );
        assert_eq!(
            (s.first_ms.p50, s.first_ms.p95, s.early),
            (Some(2.), Some(5.), 1)
        );
        assert_eq!(s.completion_rate, None);
        assert_eq!(summarize(&rows[7..]).first_ms.p95, None);
        assert_eq!(summarize(&[]).delivery_rate, None);
    }
    #[test]
    fn one_hundred_starts() {
        let rows: Vec<_> = (0..102)
            .map(|i| {
                let mut t = trial(None);
                if i % 4 != 3 {
                    t.receive(200 * MS, None);
                }
                t.fault = i % 4 == 0;
                t.ambiguous = i % 4 <= 1;
                t.finish(i >= 100, false)
            })
            .collect();
        let s = summarize(&rows);
        assert_eq!((s.started, s.warmups), (100, 2));
        assert_eq!(
            (s.fault, s.ambiguous, s.delivered, s.timeout),
            (25, 25, 25, 25)
        );
        assert_eq!(s.first_ms.n, 0);
    }
    #[test]
    fn osc_shape() {
        let good = b"/chatbox/input\0\0,sTF\0\0\0\0a\0\0\0";
        assert!(valid_caption(good));
        for i in 0..good.len() {
            assert!(!valid_caption(&good[..i]));
        }
        for i in [1, 15, 18, 19, 27] {
            let mut bad = *good;
            bad[i] = b'x';
            assert!(!valid_caption(&bad));
        }
    }
    #[test]
    fn paired_errors() {
        let mut pairs = vec![(10 * MS, 111 * MS); 19];
        pairs.push((15 * MS, 160 * MS));
        assert_eq!(incremental_error_ns(&pairs, 100 * MS).p95, Some(MS as f64));
    }
}
