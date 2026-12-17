//! Single-writer history. All timestamps are monotonic nanoseconds in receipt order.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

// Serde also accepts {"variant": null} for unit variants. Capture codes are
// strings. Borrow unescaped codes so decoding each event needs no extra copies.
#[derive(Deserialize)]
struct Code<'a>(#[serde(borrow)] std::borrow::Cow<'a, str>);

pub(crate) fn code<'de, D, T>(decoder: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let Code(value) = Code::deserialize(decoder)?;
    T::deserialize(serde::de::value::StrDeserializer::new(&value))
}

pub(crate) fn optional_code<'de, D, T>(decoder: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    Option::<Code>::deserialize(decoder)?
        .map(|Code(value)| T::deserialize(serde::de::value::StrDeserializer::new(&value)))
        .transpose()
}

pub(crate) const LIMIT: usize = 65_536;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Node,
    Port,
    Link,
    Default,
    Mark,
    Gap,
    Load,
    Trial,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Snapshot,
    Add,
    Remove,
    Change,
    Dropout,
    Overflow,
    Lost,
    Sample,
    Start,
    Stop,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Registry,
    Metadata,
    Control,
    Host,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Active,
    Idle,
    Error,
    Suspended,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub seq: u64,
    pub t_ns: i64,
    #[serde(deserialize_with = "code")]
    pub kind: Kind,
    #[serde(deserialize_with = "code")]
    pub source: Source,
    pub epoch: u64,
    pub object_id: u64,
    pub generation: u64,
    #[serde(deserialize_with = "code")]
    pub op: Op,
    pub from: Option<u64>,
    pub to: Option<u64>,
    pub trial_id: Option<u64>,
    pub lost: Option<u64>,
    #[serde(default, deserialize_with = "optional_code")]
    pub state: Option<State>,
    pub interval_ns: Option<i64>,
    pub cpu_permille: Option<u16>,
    pub memory_bytes: Option<u64>,
}
impl Record {
    pub fn new(t_ns: i64, kind: Kind, op: Op, object_id: u64) -> Self {
        let source = match kind {
            Kind::Default => Source::Metadata,
            Kind::Load => Source::Host,
            Kind::Mark | Kind::Gap | Kind::Trial => Source::Control,
            _ => Source::Registry,
        };
        Self {
            seq: 0,
            t_ns,
            kind,
            source,
            epoch: 1,
            object_id,
            generation: 1,
            op,
            from: None,
            to: None,
            trial_id: None,
            lost: None,
            state: None,
            interval_ns: None,
            cpu_permille: None,
            memory_bytes: None,
        }
    }
}

// A gap represents the events already lost, not one additional observation.
fn loss_count<'a>(rows: impl IntoIterator<Item = &'a Record>) -> Option<u64> {
    rows.into_iter().try_fold(0u64, |count, r| {
        count.checked_add(if r.kind == Kind::Gap { r.lost? } else { 1 })
    })
}

pub struct Window {
    pub id: u64,
    pub mark: i64,
    pub start: i64,
    pub end: i64,
    pub events: Vec<Record>,
    pub omitted: u64,
}
impl Window {
    fn append(&mut self, event: Record) {
        // The mark already has a reserved slot. Keep it when its first successor arrives.
        if self.events.len() == LIMIT
            && self
                .events
                .last()
                .is_some_and(|r| r.kind == Kind::Mark && r.object_id == self.id)
        {
            let lost = loss_count(&self.events[..2]);
            self.events.remove(0);
            self.start = self.events[1].t_ns;
            let mut gap = Record::new(self.start, Kind::Gap, Op::Overflow, 0);
            gap.seq = self.events[0].seq;
            gap.lost = lost;
            self.events[0] = gap;
        }
        let len = self.events.len();
        if len < LIMIT {
            // Near the limit, doubling would reserve space the window cannot use.
            if len == self.events.capacity() && len > LIMIT / 2 {
                self.events.reserve_exact(LIMIT - len);
            }
            self.events.push(event);
        } else {
            let last = self.events.last_mut().unwrap();
            // Only the first overflow displaces a stored row.
            self.omitted += if self.omitted == 0 { 2 } else { 1 };
            *last = Record {
                seq: last.seq,
                epoch: last.epoch,
                lost: loss_count([&*last, &event]),
                ..Record::new(last.t_ns, Kind::Gap, Op::Overflow, 0)
            };
        }
    }
    fn finish(mut self, now: i64) -> Self {
        self.end = self.end.min(now);
        if self.omitted > 0 {
            self.end = self.events.last().unwrap().t_ns;
        }
        for row in &mut self.events {
            row.t_ns -= self.mark;
        }
        self.start -= self.mark;
        self.end -= self.mark;
        self
    }
}

pub struct Recorder {
    before: i64,
    after: i64,
    start: i64,
    seq: u64,
    marks: u64,
    baseline: BTreeMap<(Kind, u64), Record>,
    history: VecDeque<Record>,
    active: Vec<Window>,
    overflow: Option<Record>,
}
impl Recorder {
    pub fn new(start: i64, before: i64, after: i64) -> Self {
        Self {
            start,
            before,
            after,
            seq: 0,
            marks: 0,
            baseline: BTreeMap::new(),
            history: VecDeque::new(),
            active: vec![],
            overflow: None,
        }
    }
    fn expire(&mut self, now: i64) {
        let cutoff = now - self.before;
        while self.history.front().is_some_and(|r| r.t_ns < cutoff) {
            let r = self.history.pop_front().unwrap();
            let key = (r.kind, r.object_id);
            match r.kind {
                Kind::Gap => self.baseline.clear(),
                Kind::Link | Kind::Node | Kind::Port | Kind::Default => {
                    if r.op == Op::Remove {
                        self.baseline.remove(&key);
                    } else {
                        let mut state = r;
                        if state.kind == Kind::Default {
                            // The previous input belongs only to the change event.
                            state.from = None;
                        }
                        self.baseline.insert(key, state);
                    }
                }
                _ => (),
            }
        }
    }
    pub fn push(&mut self, mut row: Record) {
        self.expire(row.t_ns);
        self.seq += 1;
        row.seq = self.seq;
        for window in &mut self.active {
            if row.t_ns <= window.end {
                window.append(row);
            }
        }
        if self.history.len() == LIMIT {
            let old = self.history.pop_front().unwrap();
            self.baseline.clear();
            // Keep the first drop for count attribution. The latest drop bounds
            // the retained history through self.start.
            let first_drop = self.overflow.as_ref().map_or(old.t_ns, |gap| gap.t_ns);
            let mut gap = Record::new(first_drop, Kind::Gap, Op::Overflow, 0);
            gap.seq = old.seq;
            gap.lost = loss_count(self.overflow.iter().chain([&old]));
            self.overflow = Some(gap);
            self.start = old.t_ns;
        }
        self.history.push_back(row);
    }
    pub fn mark(&mut self, now: i64) -> Result<u64, &'static str> {
        if self.active.len() >= 4 {
            return Err(
                "Mark rejected: four windows already open. This request was not queued. Wait for 'Saved mark' in naberius diagnose. A later mark will have a new timestamp.",
            );
        }
        self.expire(now);
        self.marks += 1;
        let requested_start = now - self.before;
        let mut start = self.start.max(requested_start);
        let overflow = self.overflow.map(|mut gap| {
            // The cumulative count cannot be split across the requested boundary.
            if gap.t_ns < requested_start {
                gap.lost = None;
            }
            gap.t_ns = start;
            gap
        });
        let rows = self.baseline.len() + self.history.len() + usize::from(overflow.is_some());
        let mut events = Vec::with_capacity((rows + 1).min(LIMIT));
        let snapshot = move |r: &Record| Record {
            op: Op::Snapshot,
            t_ns: start,
            ..*r
        };
        if rows < LIMIT {
            events.extend(overflow);
            events.extend(self.baseline.values().map(snapshot));
            events.sort_unstable_by_key(|r| r.seq);
            events.extend(&self.history);
        } else {
            // Reserve one slot each for the gap and the mark.
            let cut = self.history.len().saturating_sub(LIMIT - 2);
            let keep = (LIMIT - 2).saturating_sub(self.history.len());
            if keep == 0 {
                start = self.history[cut].t_ns;
            }
            let mut gap = Record::new(start, Kind::Gap, Op::Overflow, 0);
            let dropped = self.baseline.len() - keep;
            gap.lost = loss_count(overflow.iter().chain(self.history.range(..cut)))
                .and_then(|lost| lost.checked_add(dropped as u64));
            if keep == 0 {
                // Only the last discarded sequence is needed. The baseline is
                // nonempty when history alone leaves room for the gap and mark.
                gap.seq = if cut > 0 {
                    self.history[cut - 1].seq
                } else {
                    self.baseline.values().map(|r| r.seq).max().unwrap()
                };
                events.push(gap);
            } else {
                // Sort references by sequence, not object ID. Only copy retained states.
                let mut states: Vec<_> = self.baseline.values().collect();
                // When most states are discarded, partition at the gap sequence
                // and sort only the newer states. Otherwise use one full sort.
                if dropped > keep {
                    let (_, _, retained) =
                        states.select_nth_unstable_by_key(dropped - 1, |r| r.seq);
                    retained.sort_unstable_by_key(|r| r.seq);
                } else {
                    states.sort_unstable_by_key(|r| r.seq);
                }
                gap.seq = states[dropped - 1].seq;
                events.push(gap);
                events.extend(states[dropped..].iter().copied().map(snapshot));
            }
            events.extend(self.history.range(cut..));
        }
        self.active.push(Window {
            id: self.marks,
            mark: now,
            start,
            end: now + self.after,
            events,
            omitted: 0,
        });
        self.push(Record::new(now, Kind::Mark, Op::Dropout, self.marks));
        Ok(self.marks)
    }
    // Close only after every event at the inclusive endpoint has been processed.
    pub fn take(&mut self, now: i64, stop: bool) -> Vec<Window> {
        self.active
            .extract_if(.., |w| stop || now > w.end)
            .map(|w| w.finish(now))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(t: i64, op: Op) -> Record {
        Record {
            from: Some(1),
            to: Some(2),
            ..Record::new(t, Kind::Link, op, 3)
        }
    }

    #[test]
    fn ring_loss_counts_only_apply_when_the_requested_history_covers_all_drops() {
        let mut recorder = Recorder::new(0, 10, 0);
        recorder.push(link(0, Op::Add));
        for _ in 0..=LIMIT {
            recorder.push(link(1, Op::Change));
        }
        // The first two discarded rows straddle the second window's cutoff.
        recorder.mark(10).unwrap();
        recorder.mark(11).unwrap();
        recorder.mark(30).unwrap();
        let windows = recorder.take(31, false);
        let first_gap = |w: &Window| {
            let gap = w.events[0];
            assert_eq!((gap.kind, gap.op), (Kind::Gap, Op::Overflow));
            assert_eq!(gap.t_ns, w.start);
            gap.lost
        };
        assert_eq!(first_gap(&windows[0]), Some(4));
        assert_eq!(first_gap(&windows[1]), None);
        assert_eq!(first_gap(&windows[2]), None);
    }

    #[test]
    fn nested_gaps_keep_unknown_counts_and_sum_known_losses() {
        for lost in [None, Some(7), Some(u64::MAX)] {
            let mut r = Recorder::new(0, 30, 10);
            let mut gap = Record::new(0, Kind::Gap, Op::Lost, 0);
            gap.lost = lost;
            r.push(gap);
            for _ in 0..=LIMIT {
                r.push(link(0, Op::Add));
            }
            r.mark(1).unwrap();
            gap.t_ns = 2;
            r.push(link(2, Op::Add));
            r.push(gap);
            r.push(link(3, Op::Remove));
            let w = r.take(12, false).pop().unwrap();
            // The ring and prefix together dropped the first gap and four links.
            assert_eq!(w.events[0].lost, lost.and_then(|n| n.checked_add(4)));
            assert_eq!(
                w.events.last().unwrap().lost,
                lost.and_then(|n| n.checked_add(2))
            );
        }
    }

    #[test]
    fn tail_gap_has_no_displaced_link_fields() {
        let mut r = Recorder::new(0, 30, 10);
        r.mark(1).unwrap();
        for _ in 0..LIMIT {
            r.push(link(2, Op::Add));
        }
        let w = r.take(12, false).pop().unwrap();
        let last = w.events.last().unwrap();
        assert_eq!(last.kind, Kind::Gap);
        assert_eq!((last.object_id, last.from, last.to), (0, None, None));
        assert_eq!((last.seq, last.t_ns, last.lost), (LIMIT as u64, 1, Some(2)));
        assert_eq!(last.source, Source::Control);
        assert_eq!(last.op, Op::Overflow);
    }

    #[test]
    fn switch_at_inclusive_edges_and_baseline() {
        let mut r = Recorder::new(0, 10, 5);
        r.push(link(1, Op::Add));
        r.push(link(10, Op::Remove));
        r.mark(20).unwrap();
        r.push(link(25, Op::Add));
        assert!(r.take(25, false).is_empty());
        r.push(link(26, Op::Remove));
        let w = r.take(26, false).pop().unwrap();
        assert_eq!(
            w.events.iter().map(|r| (r.t_ns, r.op)).collect::<Vec<_>>(),
            [
                (-10, Op::Snapshot),
                (-10, Op::Remove),
                (0, Op::Dropout),
                (5, Op::Add)
            ]
        );
        assert!(w.events.windows(2).all(|p| p[0].seq < p[1].seq));
    }

    #[test]
    fn rejected_marks_do_not_reserve_an_id_or_timestamp() {
        let mut recorder = Recorder::new(0, 30, 10);
        for t in 0..4 {
            recorder.mark(t).unwrap();
        }
        assert!(recorder.take(10, false).is_empty());
        assert!(recorder.mark(10).is_err());
        assert_eq!(recorder.take(11, false).len(), 1);
        assert_eq!(recorder.mark(11), Ok(5));
        let window = recorder.take(22, false).pop().unwrap();
        assert_eq!(window.mark, 11);
        assert!(!window.events.iter().any(|r| r.t_ns == -1));
    }

    #[test]
    fn no_mark_no_output_and_independent_partial_windows() {
        let mut r = Recorder::new(10, 30, 10);
        r.push(link(10, Op::Add));
        assert!(r.take(11, true).is_empty());
        for n in 1..=4 {
            assert_eq!(r.mark(10 + n), Ok(n as u64));
        }
        assert!(r.mark(15).is_err());
        let windows = r.take(16, true);
        assert_eq!(windows.len(), 4);
        for (i, w) in windows.iter().enumerate() {
            assert_eq!((w.start, w.end), (-1 - i as i64, 5 - i as i64));
            assert_eq!(w.events[i + 1].t_ns, 0);
        }
    }

    #[test]
    fn mark_reserves_space_for_snapshots_history_and_the_mark_together() {
        let mut recorder = Recorder::new(0, 10, 0);
        for id in (1..=1024).rev() {
            recorder.push(Record::new(0, Kind::Node, Op::Add, id));
        }
        recorder.push(link(11, Op::Add));
        recorder.mark(12).unwrap();
        let window = recorder.take(13, false).pop().unwrap();
        assert_eq!(window.events.len(), 1026);
        assert_eq!(window.events.capacity(), window.events.len());
        assert!(
            window
                .events
                .windows(2)
                .all(|pair| pair[0].seq < pair[1].seq)
        );
        assert_eq!(window.events[1023].op, Op::Snapshot);
        assert_eq!(window.events[1024].op, Op::Add);
        assert_eq!(window.events[1025].op, Op::Dropout);
    }

    #[test]
    fn partial_snapshot_trimming_keeps_the_newest_states_in_sequence_order() {
        for prior_loss in [false, true] {
            let mut r = Recorder::new(0, 10, 0);
            if prior_loss {
                r.push(link(0, Op::Add));
            }
            for id in (1..=LIMIT as u64).rev() {
                r.push(Record::new(1, Kind::Node, Op::Add, id));
            }
            r.push(link(12, Op::Change));
            r.mark(13).unwrap();
            let w = r.take(14, false).pop().unwrap();
            assert_eq!(w.events.len(), LIMIT);
            assert_eq!(w.events.capacity(), LIMIT);
            assert_eq!(w.events[0].lost, (!prior_loss).then_some(3));
            assert_eq!(w.events[0].seq, 3 + u64::from(prior_loss));
            assert_eq!(w.events[1].object_id, LIMIT as u64 - 3);
            assert_eq!(w.events[1].t_ns, -10);
            assert_eq!(w.events[LIMIT - 3].object_id, 1);
            assert_eq!(w.events[LIMIT - 2].op, Op::Change);
            assert_eq!(w.events[LIMIT - 1].op, Op::Dropout);
            assert!(w.events.windows(2).all(|pair| pair[0].seq < pair[1].seq));
        }
    }

    #[test]
    fn trimmed_snapshots_keep_sequence_order_across_the_partition_boundary() {
        for keep in [1, 15, 16, 17] {
            let mut r = Recorder::new(0, 10, 0);
            // Object ID order differs from arrival order.
            let ids = (0..32).map(|i| (i * 13) % 32 + 1).collect::<Vec<_>>();
            for &id in &ids {
                r.push(Record::new(0, Kind::Node, Op::Add, id));
            }
            for _ in 0..LIMIT - 2 - keep {
                r.push(link(11, Op::Change));
            }
            r.mark(12).unwrap();
            let window = r.take(13, false).pop().unwrap();
            let dropped = ids.len() - keep;
            assert_eq!(window.events[0].seq, dropped as u64);
            assert_eq!(window.events[0].lost, Some(dropped as u64));
            let retained = window.events[1..=keep].iter().map(|r| r.object_id);
            assert!(retained.eq(ids[dropped..].iter().copied()));
            assert_eq!(window.events[keep + 1].op, Op::Change);
        }
    }

    #[test]
    fn trimming_all_snapshots_preserves_the_gap_boundary_and_loss_count() {
        for (history_len, gap_seq) in [(LIMIT - 2, 3), (LIMIT - 1, 5), (LIMIT, 6)] {
            let mut r = Recorder::new(0, 10, 0);
            for id in (1..=3).rev() {
                r.push(Record::new(0, Kind::Node, Op::Add, id));
            }
            // An expired sample does not contribute a snapshot or a lost row.
            r.push(Record::new(0, Kind::Load, Op::Sample, 0));
            let mut gap = Record::new(11, Kind::Gap, Op::Lost, 0);
            gap.lost = Some(7);
            r.push(gap);
            for _ in 1..history_len {
                r.push(link(12, Op::Change));
            }
            r.mark(13).unwrap();
            let w = r.take(14, false).pop().unwrap();
            let trimmed = history_len - (LIMIT - 2);
            let first = w.events[0];
            assert_eq!(w.events.len(), LIMIT);
            assert_eq!(first.kind, Kind::Gap);
            assert_eq!(first.seq, gap_seq);
            assert_eq!(
                first.lost,
                Some(if trimmed == 0 { 3 } else { 9 + trimmed as u64 })
            );
            assert_eq!(first.t_ns, if trimmed == 0 { -2 } else { -1 });
            assert_eq!(first.t_ns, w.start);
            assert_eq!(w.events[1].seq, 5 + trimmed as u64);
            assert_eq!(w.events.last().unwrap().kind, Kind::Mark);
        }
    }

    #[test]
    fn trimmed_window_releases_excess_snapshot_capacity() {
        let mut recorder = Recorder::new(0, 10, 5);
        for id in 1..=1024 {
            recorder.push(Record::new(0, Kind::Node, Op::Add, id));
        }
        for _ in 0..LIMIT {
            recorder.push(link(11, Op::Change));
        }
        recorder.mark(12).unwrap();
        let window = &recorder.active[0];
        assert_eq!(window.events.len(), LIMIT);
        assert_eq!(window.events[0].lost, Some(1024 + 2));
        assert_eq!(window.events.last().unwrap().kind, Kind::Mark);
        assert_eq!(window.events.capacity(), LIMIT);
    }

    #[test]
    fn exact_capacity_only_reports_loss_when_another_event_arrives() {
        for extra in 0..=2 {
            let mut r = Recorder::new(0, 30, 10);
            for _ in 1..LIMIT {
                r.push(link(0, Op::Add));
            }
            r.mark(1).unwrap();
            for t in 0..extra {
                r.push(link(2 + t, Op::Remove));
            }
            let w = r.take(12, false).pop().unwrap();
            assert_eq!(w.events.len(), LIMIT);
            assert_eq!(w.events.capacity(), LIMIT);
            assert_eq!(w.events.iter().filter(|e| e.kind == Kind::Mark).count(), 1);
            assert!(w.events.windows(2).all(|p| p[0].seq < p[1].seq));
            let gaps = w.events.iter().filter(|e| e.kind == Kind::Gap).count();
            let lost: u64 = w.events.iter().filter_map(|e| e.lost).sum();
            assert_eq!(lost, extra as u64 + gaps as u64);
            if extra == 0 {
                assert_eq!(gaps, 0);
            }
        }
    }

    #[test]
    fn overflow_keeps_mark_and_signals_loss_on_both_sides() {
        let mut r = Recorder::new(0, 30, 10);
        for _ in 0..=LIMIT {
            r.push(link(0, Op::Add));
        }
        r.mark(1).unwrap();
        r.push(link(2, Op::Remove));
        r.push(link(3, Op::Add));
        let w = r.take(12, false).pop().unwrap();
        assert_eq!(w.events.len(), LIMIT);
        assert_eq!(w.events.first().unwrap().kind, Kind::Gap);
        assert_eq!(w.events.last().unwrap().lost, Some(2));
        assert!(w.events.iter().any(|e| e.kind == Kind::Mark));
    }
}
