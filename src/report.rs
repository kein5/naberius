use crate::recorder::{Kind, Op, Record, Source, State};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt::{self, Write as _},
    fs,
    io::{self, BufRead, BufReader, BufWriter, Write},
    path::Path,
};
use zip::{ZipWriter, write::SimpleFileOptions};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stop {
    Complete,
    Interrupted,
    Disconnected,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatisticsReason {
    Unsupported,
}

#[derive(Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u8,
    pub mark_id: u64,
    pub target_object_id: Option<u64>,
    pub requested_ns: [i64; 2],
    pub actual_ns: [i64; 2],
    pub stats_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(default, deserialize_with = "crate::recorder::optional_code")]
    pub statistics_reason: Option<StatisticsReason>,
    pub gaps: u64,
    #[serde(deserialize_with = "crate::recorder::code")]
    pub stop: Stop,
}

// Preserve nanoseconds even for intervals too large to represent exactly as f64.
fn milliseconds(ns: impl Into<i128>) -> impl fmt::Display {
    let ns = ns.into();
    let sign = if ns < 0 { "-" } else { "" };
    let magnitude = ns.unsigned_abs();
    fmt::from_fn(move |f| {
        write!(
            f,
            "{sign}{}.{:06}",
            magnitude / 1_000_000,
            magnitude % 1_000_000
        )
    })
}

// Write directly into the timeline, leaving absent fields empty.
fn csv_number(prefix: &'static str, value: Option<impl fmt::Display>) -> impl fmt::Display {
    fmt::from_fn(move |f| match &value {
        Some(n) => write!(f, "{prefix}{n}"),
        None => Ok(()),
    })
}

fn capture_error(name: &str, offset: usize, err: serde_json::Error) -> io::Error {
    if err.is_io() {
        return err.into();
    }
    // Serde diagnostics can quote private values from the local capture.
    let line = offset + err.line();
    if err.is_eof() {
        return io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Incomplete JSON in {name} at line {line}. Check that the capture was fully saved or copied."
            ),
        );
    }
    let problem = if err.is_syntax() {
        "JSON parse error"
    } else {
        "Invalid data"
    };
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "{problem} in {name} at line {line}, column {}",
            err.column()
        ),
    )
}

// Derived struct deserializers also accept positional arrays. Capture files
// require named fields, so stream only JSON objects into the typed decoder.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        struct Fields<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Fields<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                map: M,
            ) -> Result<Self::Value, M::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Object)
            }
        }

        decoder.deserialize_map(Fields(std::marker::PhantomData))
    }
}

fn read_error(name: &str, err: io::Error) -> io::Error {
    io::Error::new(
        err.kind(),
        format!("Could not read {name} ({err}). Check that the saved capture is still accessible."),
    )
}

fn unexpected_bom(name: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "{name} starts with a UTF-8 byte order mark (BOM). Save the file as UTF-8 without a BOM."
        ),
    )
}

fn read_manifest(mut file: fs::File) -> io::Result<Manifest> {
    use std::io::Read;

    // Serde skips the bytes of ignored strings without checking their encoding.
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|err| read_error("manifest.json", err))?;
    let input = String::from_utf8(bytes).map_err(|err| {
        let prefix = &err.as_bytes()[..err.utf8_error().valid_up_to()];
        let line = prefix.iter().filter(|&&b| b == b'\n').count() + 1;
        let byte = prefix.rsplit(|&b| b == b'\n').next().unwrap().len() + 1;
        let message = if err.utf8_error().error_len().is_none() {
            format!(
                "Incomplete UTF-8 in manifest.json at line {line}, byte {byte}. Check that the capture was fully saved or copied."
            )
        } else {
            format!("Invalid UTF-8 in manifest.json at line {line}, byte {byte}")
        };
        io::Error::new(io::ErrorKind::InvalidData, message)
    })?;
    if input.starts_with('\u{feff}') {
        return Err(unexpected_bom("manifest.json"));
    }
    if input.trim_start().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "manifest.json is blank. Check that the capture was fully saved or copied.",
        ));
    }
    let unsupported = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Unsupported capture version in manifest.json. This build reads schema_version 1 only.",
        )
    };
    let m: Manifest = match serde_json::from_str(&input) {
        Ok(Object(manifest)) => manifest,
        Err(err) => {
            // A newer schema can also change or omit fields required by version 1.
            #[derive(Deserialize)]
            struct Header {
                schema_version: u64,
            }
            if err.is_data()
                && let Ok(Object(header)) = serde_json::from_str::<Object<Header>>(&input)
                && header.schema_version != 1
            {
                return Err(unsupported());
            }
            return Err(capture_error("manifest.json", 0, err));
        }
    };
    if m.schema_version != 1 {
        return Err(unsupported());
    }
    Ok(m)
}

fn open_capture_file(path: &Path, name: &str) -> io::Result<fs::File> {
    let not_regular = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{name} must be a regular file. Use the directory for a single saved mark (e.g. ./cuts/1)."
            ),
        )
    };
    // Avoid opening known devices and sockets in the first place.
    if path.metadata().is_ok_and(|meta| !meta.is_file()) {
        return Err(not_regular());
    }
    let mut options = fs::File::options();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // The entry could become a FIFO after the path check.
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_regular());
    }
    Ok(file)
}

fn files(dir: &Path) -> io::Result<BTreeMap<&'static str, String>> {
    let open = |name: &str| {
        let path = dir.join(name);
        open_capture_file(&path, name).map_err(|err| {
            #[cfg(target_os = "linux")]
            if err.raw_os_error() == Some(rustix::io::Errno::NAMETOOLONG.raw_os_error()) {
                return io::Error::new(
                    err.kind(),
                    "The capture path is too long. Use a shorter path to the directory for a single saved mark (e.g. ./cuts/1).",
                );
            }
            // Opening a child of a regular file can also return NotFound on Windows.
            let directory = dir.metadata();
            if err.kind() == io::ErrorKind::NotADirectory || directory.as_ref().is_ok_and(|m| m.is_file()) {
                io::Error::new(
                    io::ErrorKind::NotADirectory,
                    "Report requires a directory path for a single saved mark (e.g. ./cuts/1).",
                )
            } else if err.kind() == io::ErrorKind::PermissionDenied {
                io::Error::new(
                    err.kind(),
                    format!(
                        "Permission denied opening {name}. Check that you can access the directory for a single saved mark and read this file."
                    ),
                )
            } else if err.kind() == io::ErrorKind::NotFound
                && directory.is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            {
                io::Error::new(
                    err.kind(),
                    "Capture directory not found. Check the path for a single saved mark (e.g. ./cuts/1) and wait for 'Saved mark' in naberius diagnose.",
                )
            } else if err.kind() == io::ErrorKind::NotFound {
                let hint = if name == "events.jsonl" {
                    " If you copied the capture, copy both manifest.json and events.jsonl from the same mark."
                } else {
                    ""
                };
                io::Error::new(
                    err.kind(),
                    format!(
                        "Missing {name}. Use the directory for a single saved mark (e.g. ./cuts/1).{hint}"
                    ),
                )
            } else if err.raw_os_error().is_some() {
                io::Error::new(
                    err.kind(),
                    format!(
                        "Could not open {name} ({err}). Check the path to the directory for a single saved mark."
                    ),
                )
            } else {
                err
            }
        })
    };
    let m = read_manifest(open("manifest.json")?)?;
    if m.mark_id == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid mark_id in manifest.json. Expected a positive mark ID.",
        ));
    }
    if m.target_object_id == Some(0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid target_object_id in manifest.json. Expected a positive node ID or null.",
        ));
    }
    if m.gaps >= crate::recorder::LIMIT as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Invalid gaps in manifest.json. At most {} gap rows are possible because the capture must include a mark row.",
                crate::recorder::LIMIT - 1
            ),
        ));
    }
    let [lo, hi] = m.actual_ns;
    if !crate::inspector::valid_requested_window(m.requested_ns) {
        use crate::inspector::{MAX_AFTER, MAX_BEFORE, MIN_BEFORE};
        let start_valid = crate::inspector::valid_requested_window([m.requested_ns[0], 0]);
        let index = if start_valid { 1 } else { 0 };
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Invalid requested_ns in manifest.json. Check requested_ns[{index}]. Expected nanosecond offsets spanning {MIN_BEFORE} to {MAX_BEFORE} seconds before the mark and 0 to {MAX_AFTER} seconds after it."
            ),
        ));
    }
    if m.stats_available && m.statistics_reason.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Inconsistent statistics in manifest.json. Omit statistics_reason when stats_available is true.",
        ));
    }
    let reason = if lo > hi {
        Some("The recorded range starts after it ends.")
    } else if lo > 0 {
        Some("The recorded range starts after the mark at zero.")
    } else if hi < 0 {
        Some("The recorded range ends before the mark at zero.")
    } else if lo < m.requested_ns[0] {
        Some("The recorded range starts earlier than requested_ns allows.")
    } else if hi > m.requested_ns[1] {
        Some("The recorded range ends later than requested_ns allows.")
    } else {
        None
    };
    if let Some(reason) = reason {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid actual_ns in manifest.json. {reason}"),
        ));
    }
    // Only explicit typed fields cross the publication boundary.
    let mut manifest = json!({"schema_version":1,"requested_ns":m.requested_ns,"actual_ns":m.actual_ns,
        "stats_available":m.stats_available,"gaps":m.gaps,"stop":m.stop});
    if let Some(reason) = &m.statistics_reason {
        manifest["statistics_reason"] = json!(reason);
    }
    let mut aliases = BTreeMap::new();
    let mut trial_aliases = BTreeMap::new();
    let mut timeline = String::from(
        "t_ms,kind,object,from,to,op,lost,state,interval_ns,cpu_permille,memory_bytes,role\n",
    );
    let mut has_link = false;
    let mut removed = 0;
    let mut added = 0;
    let mut default_updates = 0;
    let mut default_updates_after_mark = 0u64;
    let mut nearest_default: Option<(Record, usize)> = None;
    let mut first_path_error = None;
    let mut tracked_object = None;
    let mut tracking_break_line: Option<usize> = None;
    let mut active_after_error = None;
    let mut removed_after_error = None;
    let mut removal = None;
    let mut addition = None;
    let mut nearest_link: Option<(Record, usize)> = None;
    let mut mark_lines = BTreeMap::new();
    let mut mark_position = None;
    let mut gaps = 0u64;
    let mut overflow_gaps = 0u64;
    let mut gaps_after_mark = 0u64;
    let mut overflow_before = false;
    let mut overflow_after = false;
    let mut nearest_gap: Option<(Record, usize)> = None;
    // At most 65,536 rows can contribute a u64 count each.
    let mut known_losses = 0u128;
    let mut unknown_loss = false;
    let mut host_samples = 0;
    let mut cpu_readings = 0;
    let mut highest_cpu = None;
    let mut cpu_across_mark = None;
    let mut memory_readings = 0;
    let mut highest_memory = None;
    let mut first_other_load_line: Option<usize> = None;
    let mut last = None;
    let mut rows = BufReader::new(open("events.jsonl")?);
    let event_error = |err| read_error("events.jsonl", err);
    let mut bytes = Vec::new();
    for index in 0..crate::recorder::LIMIT {
        bytes.clear();
        if rows.read_until(b'\n', &mut bytes).map_err(event_error)? == 0 {
            break;
        }
        let terminated = bytes.last() == Some(&b'\n');
        if terminated {
            bytes.pop();
        }
        let line = std::str::from_utf8(&bytes).map_err(|err| {
            let location = format!(
                "events.jsonl at line {}, byte {}",
                index + 1,
                err.valid_up_to() + 1
            );
            let message = if !terminated && err.error_len().is_none() {
                format!(
                    "Incomplete UTF-8 in {location}. \
                     Check that the capture was fully saved or copied."
                )
            } else {
                format!("Invalid UTF-8 in {location}")
            };
            io::Error::new(io::ErrorKind::InvalidData, message)
        })?;
        if index == 0 && line.starts_with('\u{feff}') {
            return Err(unexpected_bom("events.jsonl"));
        }
        if line.trim_start().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "events.jsonl line {} is blank. Each line must contain one JSON event object.",
                    index + 1
                ),
            ));
        }
        let Object(mut r): Object<Record> =
            serde_json::from_str(line).map_err(|err| capture_error("events.jsonl", index, err))?;
        // Legacy overflow rows may still carry fields from the displaced event.
        if r.kind != Kind::Gap {
            r.lost = None;
        }
        if matches!(r.kind, Kind::Node | Kind::Port | Kind::Link | Kind::Default) {
            if !matches!(r.op, Op::Snapshot | Op::Add | Op::Change | Op::Remove) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "Invalid graph operation in events.jsonl at line {}. Expected snapshot, add, change or remove.",
                        index + 1
                    ),
                ));
            }
            // Drop stale references before they can allocate timeline aliases.
            match r.kind {
                Kind::Node => {
                    r.from = None;
                    r.to = None;
                }
                Kind::Port => r.from = None,
                Kind::Default => {
                    r.state = None;
                    if matches!(r.op, Op::Snapshot | Op::Add) {
                        r.from = None;
                    } else if r.op == Op::Remove {
                        r.to = None;
                    }
                }
                _ => (),
            }
            // Only IDs used for aliases must be positive. Default rows use ID 0.
            for (field, id) in [
                (
                    "object_id",
                    (r.kind != Kind::Default).then_some(r.object_id),
                ),
                ("from", r.from),
                ("to", r.to),
            ] {
                if id == Some(0) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "Invalid {field} in events.jsonl at line {}. Expected a positive graph ID.",
                            index + 1
                        ),
                    ));
                }
            }
        } else {
            r.from = None;
            r.to = None;
            r.state = None;
        }
        if (r.kind, r.op) != (Kind::Load, Op::Sample) {
            r.interval_ns = None;
            r.cpu_permille = None;
            r.memory_bytes = None;
        }
        let key = (r.t_ns, r.seq);
        if !(lo..=hi).contains(&r.t_ns) {
            let reason = if r.t_ns < lo {
                "t_ns is earlier than actual_ns[0] in manifest.json."
            } else {
                "t_ns is later than actual_ns[1] in manifest.json."
            };
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Event outside the capture window in events.jsonl at line {}. {reason}",
                    index + 1
                ),
            ));
        }
        if let Some((time, seq)) = last
            && (time, seq) >= key
        {
            let reason = if time != r.t_ns {
                "t_ns is earlier than on the previous line."
            } else if seq == r.seq {
                "This row repeats the previous line's t_ns and seq."
            } else {
                "At the same t_ns, seq must increase. It decreased from the previous line."
            };
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Out-of-order event in events.jsonl at line {}. {reason}",
                    index + 1
                ),
            ));
        }
        last = Some(key);
        match (r.kind, r.op) {
            (Kind::Gap, Op::Lost | Op::Overflow) => {
                gaps += 1;
                // Rows are ordered by (t_ns, seq), including ties at the reference mark.
                gaps_after_mark += u64::from(mark_position.is_some());
                if r.op == Op::Overflow {
                    overflow_gaps += 1;
                    // A full subscription queue has no event count. Shorter windows
                    // only help with recorder capacity, not subscription throughput.
                    if r.lost.is_some_and(|n| n > 0) {
                        overflow_before |= r.t_ns < 0;
                        overflow_after |= r.t_ns > 0;
                    }
                }
                if nearest_gap
                    .is_none_or(|(gap, _)| r.t_ns.unsigned_abs() < gap.t_ns.unsigned_abs())
                {
                    // Line 1 is the header, then one line per event.
                    nearest_gap = Some((r, index + 2));
                }
                if let Some(lost) = r.lost {
                    known_losses += u128::from(lost);
                } else {
                    unknown_loss = true;
                }
            }
            (Kind::Gap, _) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "Invalid gap reason in events.jsonl at line {}. Expected lost or overflow.",
                        index + 1
                    ),
                ));
            }
            (Kind::Default, Op::Add | Op::Change | Op::Remove) => {
                default_updates += 1;
                default_updates_after_mark += u64::from(mark_position.is_some());
                // Keep the earlier observation when both are equally close to the mark.
                if nearest_default
                    .as_ref()
                    .is_none_or(|(prev, _)| r.t_ns.unsigned_abs() < prev.t_ns.unsigned_abs())
                {
                    nearest_default = Some((r, index + 2));
                }
            }
            (Kind::Load, Op::Sample) if r.interval_ns.is_some_and(|ns| ns <= 0) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "Invalid load interval_ns in events.jsonl at line {}. Expected a positive duration in nanoseconds.",
                        index + 1
                    ),
                ));
            }
            (Kind::Load, Op::Sample) if r.source == Source::Host => {
                if r.cpu_permille.is_some_and(|cpu| cpu > 1000) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "Invalid host cpu_permille in events.jsonl at line {}. Expected 0 to 1000 inclusive.",
                            index + 1
                        ),
                    ));
                }
                host_samples += 1;
                if let Some(cpu) = r.cpu_permille {
                    cpu_readings += 1;
                    if cpu_across_mark.is_none()
                        && r.t_ns > 0
                        && let Some(ns) = r.interval_ns
                        && ns > r.t_ns
                    {
                        cpu_across_mark = Some((cpu, r.t_ns - ns, r.t_ns, index + 2));
                    }
                    // Rows are chronological. Keep the first sample in a tie.
                    if highest_cpu.is_none_or(|(best, _, _, _)| cpu > best) {
                        highest_cpu = Some((cpu, r.t_ns, r.interval_ns, index + 2));
                    }
                }
                if let Some(bytes) = r.memory_bytes {
                    memory_readings += 1;
                    if highest_memory.is_none_or(|(best, _, _)| bytes > best) {
                        highest_memory = Some((bytes, r.t_ns, index + 2));
                    }
                }
            }
            (Kind::Load, Op::Sample) => {
                first_other_load_line.get_or_insert(index + 2);
            }
            (Kind::Load, _) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "Invalid load operation in events.jsonl at line {}. Expected sample.",
                        index + 1
                    ),
                ));
            }
            (Kind::Mark, op) => {
                let invalid_mark = |reason: &str| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "Invalid mark in events.jsonl at line {}. {reason}",
                            index + 1
                        ),
                    )
                };
                if op != Op::Dropout {
                    return Err(invalid_mark("Expected op to be dropout."));
                }
                if r.object_id == 0 {
                    return Err(invalid_mark("Expected a positive object_id."));
                }
                if r.object_id == m.mark_id && r.t_ns != 0 {
                    return Err(invalid_mark(
                        "Expected t_ns to be zero for the mark identified by manifest.json.",
                    ));
                }
                if let Some(first_line) = mark_lines.insert(r.object_id, index + 1) {
                    return Err(invalid_mark(&format!(
                        "Found a duplicate object_id among marks. The first mark with this ID is on line {first_line}."
                    )));
                }
                if r.object_id == m.mark_id {
                    mark_position = Some((mark_lines.len(), index + 2));
                }
            }
            (Kind::Trial, op) if !matches!(op, Op::Start | Op::Stop) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "Invalid trial phase in events.jsonl at line {}. Expected start or stop.",
                        index + 1
                    ),
                ));
            }
            (Kind::Link, Op::Remove | Op::Add) => {
                if r.op == Op::Remove {
                    removed += 1;
                    removal = Some((r, index + 2));
                } else {
                    added += 1;
                    addition = Some((r, index + 2));
                }
                // Keep the first row in timeline order when distances tie.
                if nearest_link
                    .is_none_or(|(prev, _)| r.t_ns.unsigned_abs() < prev.t_ns.unsigned_abs())
                {
                    nearest_link = Some((r, index + 2));
                }
            }
            _ => (),
        }
        has_link |= r.kind == Kind::Link;
        let role = match (r.kind, m.target_object_id) {
            (Kind::Node, Some(id)) if r.object_id == id => "target",
            (Kind::Node, Some(_)) => "upstream",
            _ => "",
        };
        let mut name = |id| {
            let next = aliases.len() + 1;
            *aliases.entry((r.epoch, id)).or_insert(next)
        };
        let object = match r.kind {
            Kind::Mark | Kind::Gap | Kind::Load | Kind::Default => csv_number("", None),
            Kind::Trial => {
                let key = (r.epoch, r.trial_id.unwrap_or(r.object_id));
                let next = trial_aliases.len() + 1;
                csv_number("T", Some(*trial_aliases.entry(key).or_insert(next)))
            }
            _ => csv_number("A", Some(name(r.object_id))),
        };
        writeln!(
            timeline,
            "{},{},{},{},{},{},{},{},{},{},{},{role}",
            milliseconds(r.t_ns),
            json!(r.kind).as_str().unwrap(),
            object,
            csv_number("A", r.from.map(&mut name)),
            csv_number("A", r.to.map(&mut name)),
            json!(r.op).as_str().unwrap(),
            csv_number("", r.lost),
            json!(r.state).as_str().unwrap_or_default(),
            csv_number("", r.interval_ns),
            csv_number("", r.cpu_permille),
            csv_number("", r.memory_bytes)
        )
        .expect("writing to a String cannot fail");
        // A removal carries the last known state of the departing object.
        if first_path_error.is_none()
            && matches!(r.kind, Kind::Node | Kind::Link)
            && matches!(r.op, Op::Snapshot | Op::Add | Op::Change)
            && r.state == Some(State::Error)
        {
            let label = match role {
                "target" => "the target node",
                "upstream" => "an upstream node",
                _ if r.kind == Kind::Link => "a link",
                _ => "a node",
            };
            first_path_error = Some((r, label, index + 2));
            tracked_object = Some(r);
        } else if let Some(error) = &tracked_object {
            if r.kind == Kind::Gap || r.epoch != error.epoch {
                tracked_object = None;
                tracking_break_line = Some(index + 2);
            } else if r.kind == error.kind && r.object_id == error.object_id {
                if r.generation == error.generation && r.op == Op::Remove {
                    removed_after_error = Some((r.t_ns, index + 2));
                    tracked_object = None;
                } else if r.generation != error.generation || r.op != Op::Change {
                    tracked_object = None;
                    tracking_break_line = Some(index + 2);
                } else if r.state == Some(State::Active) {
                    active_after_error = Some((r.t_ns, index + 2));
                    tracked_object = None;
                }
            }
        }
    }
    if !rows.fill_buf().map_err(event_error)?.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "events.jsonl exceeds the limit of {} events per mark. Line {} is the first extra line. Use the original manifest.json and events.jsonl from the same saved mark.",
                crate::recorder::LIMIT,
                crate::recorder::LIMIT + 1
            ),
        ));
    }
    let Some((mark_position, mark_line)) = mark_position else {
        let message = if last.is_none() {
            "events.jsonl is empty. Check that the capture was fully saved or copied.".to_owned()
        } else if let Some(line) = mark_lines.values().min() {
            format!(
                "No mark in events.jsonl matches mark_id in manifest.json. The first mark is on line {line} of events.jsonl. Check that both files came from the same saved mark."
            )
        } else {
            "events.jsonl contains no mark rows. Check that the capture was fully saved or copied."
                .to_owned()
        };
        return Err(io::Error::new(io::ErrorKind::InvalidData, message));
    };
    if gaps != m.gaps {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Gap row counts differ. The gaps field in manifest.json is {} and the count in events.jsonl is {gaps}. Check that both files are complete and belong together.",
                m.gaps
            ),
        ));
    }
    let (removal, removed_line) = removal.unzip();
    let (addition, added_line) = addition.unzip();
    let separate_epochs = matches!((removed, added, removal, addition),
        (1, 1, Some(old), Some(new)) if old.epoch != new.epoch);
    let mut link_note = match (removed, added, nearest_gap, removal, addition) {
        (_, _, Some((gap, line)), _, _) => {
            let row_note = if gaps > 1 {
                let count = gap
                    .lost
                    .map_or_else(|| "unknown".to_owned(), |n| n.to_string());
                let before = gaps - gaps_after_mark;
                format!(
                    " The lost event count for that row is {count}. Gap rows in timeline order ({before} before the reference mark, {gaps_after_mark} after)."
                )
            } else {
                String::new()
            };
            let order_note = if gap.t_ns == 0 {
                let side = if line < mark_line { "before" } else { "after" };
                format!(" This row appears {side} the reference mark in the CSV.")
            } else {
                String::new()
            };
            let lost_gaps = gaps - overflow_gaps;
            let total = match (unknown_loss, known_losses) {
                (false, n) => n.to_string(),
                (true, 0) => "unknown".to_owned(),
                (true, 1) => "unknown. At least 1 event was lost".to_owned(),
                (true, n) => format!("unknown. At least {n} events were lost"),
            };
            format!(
                "\n\nGap rows by operation (`overflow` {overflow_gaps}, `lost` {lost_gaps}). The total number of lost events is {total}. The gap row nearest the mark is at {} ms (`{}`) on line {line} of timeline.csv.{order_note}{row_note} Gaps prevent a reliable link interval estimate.",
                milliseconds(gap.t_ns),
                json!(gap.op).as_str().unwrap()
            )
        }
        (1, 0, None, _, _) | (0, 1, None, _, _) | (2.., _, None, _, _) | (_, 2.., None, _, _) => {
            let repeated = removed > 1 || added > 1;
            let (link, line) = nearest_link.expect("counted link notifications");
            let action = if link.op == Op::Add {
                "addition"
            } else {
                "removal"
            };
            let mut note = if repeated {
                format!(
                    "\n\nOf the link additions and removals, the event nearest the mark was the {action} of A{}",
                    aliases[&(link.epoch, link.object_id)]
                )
            } else {
                format!("\n\nThe timeline records a link {action}")
            };
            if let Some(from) = link.from {
                write!(note, " from A{}", aliases[&(link.epoch, from)]).unwrap();
            }
            if let Some(to) = link.to {
                write!(note, " to A{}", aliases[&(link.epoch, to)]).unwrap();
            }
            write!(
                note,
                " at {} ms on line {line} of timeline.csv.",
                milliseconds(link.t_ns)
            )
            .unwrap();
            note.push_str(match (link.from, link.to) {
                (None, Some(_)) => " The link source is unknown.",
                (Some(_), None) => " The link destination is unknown.",
                (None, None) => " Both link endpoints are unknown.",
                (Some(_), Some(_)) if repeated => {
                    " Compare the endpoints to check which links changed."
                }
                (Some(_), Some(_)) => "",
            });
            note
        }
        (1, 1, None, Some(old), Some(new)) if separate_epochs => format!(
            "\n\nThe link removal at {} ms and the addition at {} ms belong to different recording epochs. The timeline cannot establish whether they refer to the same path.",
            milliseconds(old.t_ns),
            milliseconds(new.t_ns)
        ),
        (1, 1, None, Some(old), Some(new)) if new.t_ns < old.t_ns => {
            format!(
                "\n\nThe timeline records the link addition at {} ms before the removal at {} ms. It shows no subsequent addition in this window.",
                milliseconds(new.t_ns),
                milliseconds(old.t_ns)
            )
        }
        (1, 1, None, Some(old), Some(new)) if old.t_ns == new.t_ns => {
            format!(
                "\n\nThe link removal and addition share the same timestamp ({} ms). The timeline cannot establish their actual order or elapsed time.",
                milliseconds(old.t_ns)
            )
        }
        (1, 1, None, Some(old), Some(new)) => {
            let alias = |id| aliases[&(old.epoch, id)];
            match (old.from, new.from, old.to, new.to) {
                (Some(from), Some(next), Some(to), Some(dest)) if from == next && to == dest => {
                    format!(
                        "\n\nFor links from A{} to A{}, the observed interval between removal and addition was {} ms, from {:.6} ms to {:.6} ms. This measures notification timing only.",
                        alias(from),
                        alias(to),
                        (new.t_ns - old.t_ns) as f64 / 1e6,
                        old.t_ns as f64 / 1e6,
                        new.t_ns as f64 / 1e6
                    )
                }
                (Some(from), Some(next), Some(to), Some(dest)) if from == next => format!(
                    "\n\nThe timeline records a link removal from A{} to A{} at {} ms and a link addition from A{} to A{} at {} ms.",
                    alias(from),
                    alias(to),
                    milliseconds(old.t_ns),
                    alias(next),
                    alias(dest),
                    milliseconds(new.t_ns)
                ),
                (Some(from), Some(next), Some(to), Some(dest)) if to == dest => {
                    format!(
                        "\n\nThe link from A{} to A{} was removed at {:.6} ms. A link from A{} to A{} was then added at {:.6} ms.",
                        alias(from),
                        alias(to),
                        old.t_ns as f64 / 1e6,
                        alias(next),
                        alias(to),
                        new.t_ns as f64 / 1e6
                    )
                }
                (Some(from), Some(next), Some(to), Some(dest)) => format!(
                    "\n\nThe removed link (A{} to A{} at {} ms) and the added link (A{} to A{} at {} ms) have different sources and destinations. These events do not establish a reconnection.",
                    alias(from),
                    alias(to),
                    milliseconds(old.t_ns),
                    alias(next),
                    alias(dest),
                    milliseconds(new.t_ns)
                ),
                _ => {
                    let endpoint = |id: Option<u64>| {
                        id.map_or_else(|| "unknown".to_owned(), |id| format!("A{}", alias(id)))
                    };
                    format!(
                        "\n\nThe timeline records a removal ({} to {}) at {} ms and an addition ({} to {}) at {} ms. At least one link endpoint is unknown, so the two events cannot be matched to the same path.",
                        endpoint(old.from),
                        endpoint(old.to),
                        milliseconds(old.t_ns),
                        endpoint(new.from),
                        endpoint(new.to),
                        milliseconds(new.t_ns)
                    )
                }
            }
        }
        _ => String::new(),
    };
    if let (1, 1, None, Some(removed_line), Some(added_line)) =
        (removed, added, nearest_gap, removed_line, added_line)
    {
        write!(
            link_note,
            " In timeline.csv, the removal is on line {removed_line} and the addition is on line {added_line}."
        )
        .unwrap();
    }
    let count = |n: u64, noun: &'static str| {
        let suffix = if n == 1 { "" } else { "s" };
        fmt::from_fn(move |f| write!(f, "{n} {noun}{suffix}"))
    };
    let default_note = if let Some((update, line)) = nearest_default {
        let transition = match (update.op, update.from, update.to) {
            (Op::Add, _, id) | (Op::Remove, id, _) => {
                let action = if update.op == Op::Add {
                    "added"
                } else {
                    "removed"
                };
                match id {
                    Some(id) => format!(
                        " The default input reference to A{} was {action}.",
                        aliases[&(update.epoch, id)]
                    ),
                    None => format!(
                        " The default input reference was {action}. The recording does not identify the referenced node."
                    ),
                }
            }
            (Op::Change, Some(from), Some(to)) if from == to => format!(
                " The default input reference pointed to A{} both before and after this update.",
                aliases[&(update.epoch, from)]
            ),
            (Op::Change, Some(from), Some(to)) => format!(
                " The default input reference changed from A{} to A{}.",
                aliases[&(update.epoch, from)],
                aliases[&(update.epoch, to)]
            ),
            (Op::Change, Some(from), None) => format!(
                " The previous reference was A{}. The new reference is unresolved.",
                aliases[&(update.epoch, from)]
            ),
            (Op::Change, None, Some(to)) => format!(
                " The previous reference is unresolved. The new reference is A{}.",
                aliases[&(update.epoch, to)]
            ),
            (Op::Change, None, None) => {
                " Neither default input reference could be resolved.".to_owned()
            }
            _ => String::new(),
        };
        let order_note = if update.t_ns == 0 {
            let side = if line < mark_line { "before" } else { "after" };
            format!(" This row appears {side} the reference mark in the CSV.")
        } else {
            String::new()
        };
        let updates = count(default_updates, "update");
        let split = if default_updates > 1 {
            let before = default_updates - default_updates_after_mark;
            format!(
                " Updates in timeline order ({before} before the reference mark, {default_updates_after_mark} after)."
            )
        } else {
            String::new()
        };
        format!(
            "\n\nThe timeline records {updates} to the default input reference.{split} The recorded update nearest the mark was at {} ms on line {line} of timeline.csv.{order_note}{transition} Default input records alone do not establish which input the application used.",
            milliseconds(update.t_ns)
        )
    } else {
        String::new()
    };
    let stop_note = match m.stop {
        Stop::Complete => "",
        Stop::Interrupted => "\n\nMonitoring was interrupted.",
        Stop::Disconnected => "\n\nMonitoring was lost.",
    };
    let mut coverage = if m.actual_ns == m.requested_ns {
        String::new()
    } else {
        let ms = |ns: i64| ns as f64 / 1e6;
        let [start, end] = m.requested_ns.map(ms);
        let [first, last] = m.actual_ns.map(ms);
        let mut note = format!(
            "\n\nPartial window. Requested {start} to {end} ms. Recorded {first} to {last} ms."
        );
        if lo > m.requested_ns[0] {
            write!(
                note,
                " The window starts {} ms later than requested.",
                ms(lo - m.requested_ns[0])
            )
            .unwrap();
        }
        if hi < m.requested_ns[1] {
            write!(
                note,
                " The window ends {} ms earlier than requested.",
                ms(m.requested_ns[1] - hi)
            )
            .unwrap();
        }
        note
    };
    if mark_lines.len() > 1 {
        write!(
            coverage,
            "\n\nThe time reference for this window is mark {mark_position} of {} in timeline.csv (line {mark_line}).",
            mark_lines.len()
        )
        .expect("writing to a String cannot fail");
    }
    let load_note = if let Some(line) = first_other_load_line {
        format!(
            "\n\nHost peaks are omitted. Line {line} of timeline.csv contains the first load sample not marked as host-wide. The load rows show individual readings."
        )
    } else if host_samples == 0 {
        "\n\nNo load samples were recorded in this window. CPU and memory usage are unknown."
            .to_owned()
    } else {
        let mut note = format!(
            "\n\nLoad samples in timeline.csv cover the whole host. CPU usage was available in {cpu_readings} of {host_samples} and memory usage in {memory_readings} of {host_samples}. The cpu_permille column uses 1000 for 100% CPU usage."
        );
        if let Some((cpu, time, interval, line)) = highest_cpu {
            write!(
                note,
                " Highest observed host CPU usage was {:.1}%",
                f64::from(cpu) / 10.0
            )
            .unwrap();
            if let Some(ns) = interval {
                // A valid interval can begin before i64::MIN relative to the mark.
                let start = i128::from(time) - i128::from(ns);
                write!(
                    note,
                    " over {} ms from {} ms to {} ms on line {line} of timeline.csv.",
                    milliseconds(ns),
                    milliseconds(start),
                    milliseconds(time)
                )
                .unwrap();
            } else {
                write!(
                    note,
                    " at {} ms on line {line} of timeline.csv. The start time of this CPU sample is unknown.",
                    milliseconds(time)
                )
                .unwrap();
            }
            let peak_spans_mark = time > 0 && interval.is_some_and(|ns| ns > time);
            if peak_spans_mark {
                note.push_str(" This CPU sample includes time both before and after the mark.");
            }
            const BEFORE_WINDOW: &str = " This CPU sample includes time before the saved window.";
            if interval.is_some_and(|ns| ns > time - lo) {
                note.push_str(BEFORE_WINDOW);
            }
            if let Some((reading, start, end, line)) = cpu_across_mark
                && !peak_spans_mark
            {
                write!(
                    note,
                    " The first CPU reading spanning the mark averaged {:.1}% from {} ms to {} ms on line {line} of timeline.csv.",
                    f64::from(reading) / 10.0,
                    milliseconds(start),
                    milliseconds(end)
                )
                .unwrap();
                if start < lo {
                    note.push_str(BEFORE_WINDOW);
                }
            }
        }
        if let Some((bytes, time, line)) = highest_memory {
            write!(
                note,
                " Highest observed host memory usage was {bytes} bytes at {:.6} ms on line {line} of timeline.csv.",
                time as f64 / 1e6
            )
            .expect("writing to a String cannot fail");
        }
        note
    };
    let error_note = if let Some((error, label, line)) = first_path_error {
        let alias = aliases[&(error.epoch, error.object_id)];
        let ms = error.t_ns as f64 / 1e6;
        let mut note = if error.op == Op::Snapshot {
            format!(
                "\n\nThe snapshot shows an error state for {label} A{alias} at {ms:.6} ms on line {line} of timeline.csv. It does not tell us when the error began."
            )
        } else {
            format!(
                "\n\nThe first object that reported an error state was {label} A{alias} at {ms:.6} ms on line {line} of timeline.csv."
            )
        };
        if let Some((time, line)) = active_after_error {
            write!(
                note,
                " The first subsequent active state for A{alias} was recorded at {:.6} ms on line {line} of timeline.csv. An active state alone cannot confirm that audio resumed.",
                time as f64 / 1e6
            )
            .expect("writing to a String cannot fail");
        } else if let Some((time, line)) = removed_after_error {
            write!(
                note,
                " A{alias} left the monitored path at {} ms on line {line} of timeline.csv before any active state was observed after the error.",
                milliseconds(time)
            )
            .expect("writing to a String cannot fail");
        } else if tracked_object.is_some() {
            write!(
                note,
                " No later active state for A{alias} was recorded in this window."
            )
            .expect("writing to a String cannot fail");
        } else if let Some(line) = tracking_break_line {
            write!(
                note,
                " Starting at line {line} of timeline.csv, the recording cannot track the same object continuously after the error."
            )
            .expect("writing to a String cannot fail");
        }
        note
    } else {
        String::new()
    };
    let mut default_hint = "";
    let (cause, next) = if gaps > 0 {
        (
            "Missing observations may hide changes in the audio path.",
            "Check the gap rows in timeline.csv. They do not show how long each gap lasted. Repeat the capture to get a continuous record around the mark.",
        )
    } else if removed > 0 {
        (
            "A change in the audio path may have interrupted the connection.",
            if separate_epochs {
                "Repeat the capture in one continuous monitoring session to compare link endpoints."
            } else {
                "Compare the removed link rows with any new links and default input changes in timeline.csv. Use endpoint aliases when available."
            },
        )
    } else {
        (
            "No link removal was recorded in this window. The cause remains unknown.",
            if active_after_error.is_some() {
                "Compare the error and active rows in timeline.csv with the mark."
            } else if removed_after_error.is_some() {
                "Compare the node's removal with the mark in timeline.csv. A node can leave the monitored path while still present in PipeWire."
            } else if tracked_object.is_some() {
                "Check the error rows in timeline.csv against the mark. If the app is still using audio, run `naberius doctor` to check the current state."
            } else if first_path_error.is_some() {
                "Check the error rows in timeline.csv against the mark."
            } else if !has_link {
                if default_updates > 0 {
                    default_hint = " Check whether the app follows the default input or uses a specific device.";
                }
                "No links were recorded. While the app is using audio, run `naberius doctor` and find the app node's current `serial`. To check its input links, replace `NUMBER` in `naberius doctor --target serial:NUMBER` with that value."
            } else if default_updates > 0 {
                "Check whether the app follows the default input or uses a specific device. Compare the default and link rows near the mark in timeline.csv."
            } else {
                "Check node states and link states near the mark in timeline.csv."
            },
        )
    };
    // Keep at least one second on each affected side so a retry still
    // captures observations on that side of the mark.
    let overflow_hint = match (
        overflow_before && m.requested_ns[0] < -1_000_000_000,
        overflow_after && m.requested_ns[1] > 1_000_000_000,
    ) {
        (true, true) => {
            " To reduce the number of events per mark, try shorter `--before` and `--after` windows."
        }
        (true, false) => " To keep fewer events before the mark, try a shorter `--before` window.",
        (false, true) => " To keep fewer events after the mark, try a shorter `--after` window.",
        _ => "",
    };
    let before_hint = if gaps == 0 && lo > m.requested_ns[0] {
        " Start monitoring earlier to capture more history before the next mark."
    } else {
        ""
    };
    let after_hint = if matches!(m.stop, Stop::Disconnected) {
        if gaps > 0 {
            " Run `naberius doctor` to check the target's current serial, even if its name is unchanged. Start a new monitoring session with `naberius diagnose`."
        } else {
            " Start a new monitoring session with `naberius diagnose`."
        }
    } else if gaps_after_mark == 0 && hi < m.requested_ns[1] && matches!(m.stop, Stop::Interrupted)
    {
        " On the next capture, wait for the corresponding `Saved mark` message before pressing Ctrl+C."
    } else {
        ""
    };
    let stats_note = match m.statistics_reason {
        Some(StatisticsReason::Unsupported) => {
            "\n\nDriver statistics were unavailable because the recorder did not support collecting them."
        }
        None if !m.stats_available => "\n\nDriver statistics were unavailable.",
        None => "",
    };
    let report = format!(
        "# Audio path observations\n\n## Observed\n{}, {}, {}. Times are relative to the mark.{link_note}{error_note}{default_note}{coverage}{stop_note}{load_note}\n\n## Possible cause\n{cause}\n\n## Next check\n{next}{default_hint}{overflow_hint}{before_hint}{after_hint}\n\n## Unknown\nCause, silence duration and what the remote listener heard.{stats_note}\n",
        count(removed, "link removal"),
        count(added, "addition"),
        count(gaps, "gap"),
    );
    Ok(BTreeMap::from([
        ("manifest.json", manifest.to_string()),
        ("timeline.csv", timeline),
        ("report.md", report),
    ]))
}

fn write_zip(file: &mut fs::File, files: BTreeMap<&'static str, String>) -> io::Result<Vec<Value>> {
    // Write through File so I/O errors omit the private staging path.
    let mut zip = ZipWriter::new(BufWriter::new(file));
    let mut entries = vec![];
    for (name, body) in files {
        zip.start_file(
            name,
            SimpleFileOptions::default().last_modified_time(zip::DateTime::default()),
        )?;
        zip.write_all(body.as_bytes())?;
        entries.push(json!({"name":name,"bytes":body.len()}));
    }
    zip.finish()?.flush()?;
    Ok(entries)
}

fn occupied() -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        "The output already exists. Choose a new ZIP path with --out.",
    )
}

fn publish_zip(temp: tempfile::NamedTempFile, out: &Path) -> io::Result<()> {
    if let Err(err) = temp.persist_noclobber(out) {
        if err.error.kind() == io::ErrorKind::AlreadyExists {
            return Err(occupied());
        }
        let cause = err.error;
        return Err(io::Error::new(
            cause.kind(),
            format!("Could not save the ZIP ({cause}). Choose a new file path with --out."),
        ));
    }
    Ok(())
}

pub fn run(dir: &Path, out: Option<&Path>) -> io::Result<Value> {
    let files = files(dir)?;
    let Some(out) = out else {
        let mut preview = json!({
            "excluded": [
                "names", "paths", "persistent identifiers", "absolute timestamps",
                "text", "audio", "raw properties", "command-line arguments", "tokens", "raw logs"
            ]
        });
        preview["files"] = Value::from_iter(files);
        return Ok(preview);
    };
    // Skip staging for occupied paths, including dangling symlinks. A new
    // entry can still appear before publication, so keep persist_noclobber.
    match out.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "The output is a directory. Include a new ZIP file name (e.g. --out diagnostic.zip).",
            ));
        }
        Ok(_) => return Err(occupied()),
        // A child of a regular file returns NotFound on Windows.
        Err(err)
            if err.kind() == io::ErrorKind::NotADirectory
                || (cfg!(windows)
                    && err.kind() == io::ErrorKind::NotFound
                    && out.parent().is_some_and(Path::is_file)) =>
        {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "The ZIP path uses a file as a parent directory. Choose an existing directory and a new file name with --out.",
            ));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        #[cfg(target_os = "linux")]
        Err(err) if err.raw_os_error() == Some(rustix::io::Errno::NAMETOOLONG.raw_os_error()) => {
            return Err(io::Error::new(
                err.kind(),
                "The ZIP output path is too long. Choose a shorter path or file name with --out.",
            ));
        }
        Err(err) => {
            let kind = err.kind();
            return Err(io::Error::new(
                kind,
                format!(
                    "Could not check the ZIP destination ({kind}). Choose a path with --out in an existing directory where you can write."
                ),
            ));
        }
    }
    // A missing directory also returns NotFound. Path::file_name alone
    // normalizes away trailing separators and "." components.
    if out.file_name().is_none() || out.components().as_path().as_os_str() != out.as_os_str() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The output path must end with a ZIP file name (e.g. --out diagnostic.zip).",
        ));
    }
    let parent = out.parent().unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|err| {
        // The tempfile diagnostic includes the full local staging path.
        let kind = err.kind();
        if kind == io::ErrorKind::NotFound {
            return io::Error::new(
                kind,
                "ZIP output directory not found. Create it first or use --out to choose a file in an existing directory.",
            );
        }
        io::Error::new(kind, format!(
            "Could not create the ZIP ({kind}). Choose a path with --out in an existing directory where you can write."
        ))
    })?;
    let entries = write_zip(temp.as_file_mut(), files).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("Could not write the ZIP ({err}). Check available space and file size limits at the --out destination."),
        )
    })?;
    publish_zip(temp, out)?;
    Ok(json!({"entries":entries}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn late_zip_collision_preserves_the_destination_and_removes_staging() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("PRIVATE.zip");
        let mut temp = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        temp.write_all(b"staged").unwrap();
        let staging = temp.path().to_path_buf();
        fs::write(&out, "sentinel").unwrap();

        let err = publish_zip(temp, &out).unwrap_err();

        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        let message = err.to_string();
        assert!(message.contains("--out"), "{message}");
        assert!(!message.contains("PRIVATE"), "{message}");
        let staging_name = staging.file_name().unwrap().to_string_lossy();
        assert!(!message.contains(&*staging_name), "{message}");
        assert_eq!(fs::read_to_string(&out).unwrap(), "sentinel");
        assert!(!staging.exists());
    }

    #[test]
    fn manifest_read_failure_identifies_the_file_without_the_local_path() {
        let dir = tempfile::tempdir().unwrap();
        let write_only = fs::File::create(dir.path().join("PRIVATE")).unwrap();
        let Err(error) = read_manifest(write_only) else {
            panic!("read from a write-only file succeeded");
        };
        let message = error.to_string();
        assert!(
            message.contains("Could not read manifest.json"),
            "{message}"
        );
        assert!(!message.contains("PRIVATE"));
    }

    #[test]
    fn capture_codes_reject_object_wrapped_variants() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let zip = root.join("report.zip");
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[0,0],"stats_available":false,"gaps":0,"stop":"complete",
            "statistics_reason":"unsupported"});
        let mark = json!(Record::new(0, Kind::Mark, Op::Dropout, 1));
        for field in ["stop", "statistics_reason", "kind", "op", "source", "state"] {
            let mut header = manifest.clone();
            let mut row = mark.clone();
            let (value, file) = if header.get(field).is_some() {
                (&mut header[field], "manifest.json")
            } else {
                (&mut row[field], "events.jsonl")
            };
            let code = value.as_str().unwrap_or("active");
            *value = json!({(code):null});
            fs::write(root.join("manifest.json"), header.to_string()).unwrap();
            fs::write(root.join("events.jsonl"), row.to_string()).unwrap();
            for dest in [None, Some(zip.as_path())] {
                let err = run(root, dest).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{field}");
                assert!(err.to_string().contains(file), "{field}: {err}");
                assert!(!zip.exists());
            }
        }
    }

    #[test]
    fn json_errors_separate_bad_syntax_from_wrong_types_without_echoing_input() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let zip = root.join("report.zip");
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[0,0],"stats_available":false,"gaps":0,"stop":"complete"})
        .to_string();
        let mark = json!(Record::new(0, Kind::Mark, Op::Dropout, 1));
        for (header, tail, expected) in [
            (
                "{\"schema_version\":1,\n\"mark_id\" \"SECRET\"}",
                "",
                "JSON parse error in manifest.json at line 2, column 11",
            ),
            (
                "{\"schema_version\":1,\n\"mark_id\":\"SECRET\"}",
                "",
                "Invalid data in manifest.json at line 2, column 18",
            ),
            (
                manifest.as_str(),
                "{\"t_ns\" \"SECRET\"}",
                "JSON parse error in events.jsonl at line 2, column 9",
            ),
            (
                manifest.as_str(),
                "{\"t_ns\":\"SECRET\"}",
                "Invalid data in events.jsonl at line 2, column 16",
            ),
        ] {
            fs::write(root.join("manifest.json"), header).unwrap();
            fs::write(root.join("events.jsonl"), format!("{mark}\n{tail}")).unwrap();
            for dest in [None, Some(zip.as_path())] {
                let err = run(root, dest).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                let message = err.to_string();
                assert_eq!(message, expected);
                assert!(!message.contains("SECRET"));
                assert!(!zip.exists());
            }
        }
    }

    #[test]
    fn capture_inputs_require_named_fields_even_when_array_positions_match() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let zip = root.join("report.zip");
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[0,0],"stats_available":false,"gaps":0,"stop":"complete"});
        let header_array = json!([
            1,
            1,
            null,
            [-1000000000, 0],
            [0, 0],
            false,
            null,
            0,
            "complete"
        ]);
        let mark = json!(Record::new(0, Kind::Mark, Op::Dropout, 1));
        let row_array = json!([
            1, 0, "mark", "control", 1, 1, 1, "dropout", null, null, null, null, null, null, null,
            null
        ]);
        for (header, row, location) in [
            (header_array, mark, "manifest.json"),
            (manifest, row_array, "events.jsonl at line 1"),
        ] {
            fs::write(root.join("manifest.json"), header.to_string()).unwrap();
            fs::write(root.join("events.jsonl"), row.to_string()).unwrap();
            for dest in [None, Some(zip.as_path())] {
                let err = run(root, dest).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                assert!(err.to_string().contains(location), "{err}");
                assert!(!zip.exists());
            }
        }
    }

    #[test]
    fn manifest_requires_utf8_even_in_ignored_fields() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let zip = root.join("report.zip");
        let path = root.join("manifest.json");
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[0,0],"stats_available":false,"gaps":0,"stop":"complete",
            "extra":{"name":"PRIVATE-音声"}});
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        fs::write(root.join("events.jsonl"), json!(mark).to_string()).unwrap();
        let input = manifest.to_string().replace("\"PRIVATE-", "\r\n\"PRIVATE-");
        fs::write(&path, &input).unwrap();
        assert!(!run(root, None).unwrap().to_string().contains("PRIVATE"));
        let raw = input.as_bytes();
        let start = input.find('声').unwrap();
        let corrupt = |offset: usize| {
            let mut bytes = raw.to_vec();
            bytes[offset] = 0xff;
            bytes
        };
        let invalid =
            |line, byte| format!("Invalid UTF-8 in manifest.json at line {line}, byte {byte}");
        let incomplete = "Incomplete UTF-8 in manifest.json at line 2, byte 13. Check that the capture was fully saved or copied.";
        for (bytes, expected) in [
            (corrupt(0), invalid(1, 1)),
            (corrupt(start), invalid(2, 13)),
            (raw[..start + 1].to_vec(), incomplete.to_owned()),
            (raw[..start + 2].to_vec(), incomplete.to_owned()),
        ] {
            fs::write(&path, bytes).unwrap();
            for dest in [None, Some(zip.as_path())] {
                let err = run(root, dest).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                assert_eq!(err.to_string(), expected);
                assert!(!zip.exists());
            }
        }
    }

    #[test]
    fn blank_and_incomplete_json_identify_the_line_without_echoing_input() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let zip = root.join("report.zip");
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-1,0],"stats_available":false,"gaps":0,"stop":"complete"})
        .to_string();
        let mark = serde_json::to_string(&Record::new(0, Kind::Mark, Op::Dropout, 1)).unwrap();
        for (header, tail, expected) in [
            ("", "", "manifest.json is blank"),
            ("  ", "", "manifest.json is blank"),
            (" \t\r\n\r\n", "", "manifest.json is blank"),
            (
                "{\n\"SECRET",
                "",
                "Incomplete JSON in manifest.json at line 2",
            ),
            (
                " \r\n{\n\"SECRET",
                "",
                "Incomplete JSON in manifest.json at line 3",
            ),
            (
                manifest.as_str(),
                "{\"SECRET",
                "Incomplete JSON in events.jsonl at line 2",
            ),
            (manifest.as_str(), "\n", "events.jsonl line 2 is blank"),
            (manifest.as_str(), " \t\r\n", "events.jsonl line 2 is blank"),
            (manifest.as_str(), "  ", "events.jsonl line 2 is blank"),
        ] {
            fs::write(root.join("manifest.json"), header).unwrap();
            fs::write(root.join("events.jsonl"), format!("{mark}\n{tail}")).unwrap();
            for dest in [None, Some(zip.as_path())] {
                let err = run(root, dest).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                let message = err.to_string();
                assert!(message.starts_with(&format!("{expected}.")), "{message}");
                assert!(!message.contains("SECRET"));
                assert!(!zip.exists());
            }
        }
    }

    #[test]
    fn leading_utf8_bom_identifies_the_capture_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let zip = root.join("report.zip");
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-1,0],"stats_available":false,"gaps":0,"stop":"complete"})
        .to_string();
        let mark = serde_json::to_string(&Record::new(0, Kind::Mark, Op::Dropout, 1)).unwrap();
        fs::write(root.join("manifest.json"), &manifest).unwrap();
        fs::write(root.join("events.jsonl"), format!("{mark}\n")).unwrap();
        run(root, None).unwrap();
        let bom = |name| {
            format!(
                "{name} starts with a UTF-8 byte order mark (BOM). Save the file as UTF-8 without a BOM."
            )
        };
        for (header, rows, expected) in [
            (
                format!("\u{feff}{manifest}"),
                format!("{mark}\n"),
                bom("manifest.json"),
            ),
            (
                manifest.clone(),
                format!("\u{feff}{mark}\n"),
                bom("events.jsonl"),
            ),
            (
                manifest.clone(),
                format!("{mark}\n\u{feff}{mark}\n"),
                "JSON parse error in events.jsonl at line 2, column 1".to_owned(),
            ),
        ] {
            fs::write(root.join("manifest.json"), header).unwrap();
            fs::write(root.join("events.jsonl"), rows).unwrap();
            for dest in [None, Some(zip.as_path())] {
                let err = run(root, dest).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                assert_eq!(err.to_string(), expected);
                assert!(!zip.exists());
            }
        }
    }

    #[test]
    fn load_rows_require_sample_operations_before_preview_or_export() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-1,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        let zip = root.join("report.zip");
        for source in [Source::Host, Source::Registry] {
            let row = Record {
                source,
                ..Record::new(-1, Kind::Load, Op::Dropout, 0)
            };
            fs::write(
                root.join("events.jsonl"),
                format!("{}\n{}\n", json!(row), json!(mark)),
            )
            .unwrap();
            for out in [None, Some(zip.as_path())] {
                let err = run(root, out).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                assert!(err.to_string().contains("events.jsonl at line 1"));
                assert!(err.to_string().contains("sample"));
            }
            assert!(!zip.exists());
        }
    }

    #[test]
    fn load_sample_bounds_apply_to_preview_and_export() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-1,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        for (source, interval, cpu, invalid_field) in [
            (Source::Host, Some(1), Some(1001), Some("cpu_permille")),
            (Source::Host, Some(0), None, Some("interval_ns")),
            (Source::Host, Some(-1), Some(0), Some("interval_ns")),
            (Source::Host, Some(1), Some(1000), None),
            (Source::Host, None, Some(0), None),
            (Source::Host, None, None, None),
            (Source::Registry, Some(-1), None, Some("interval_ns")),
            (Source::Registry, Some(0), None, Some("interval_ns")),
            (Source::Registry, Some(1), None, None),
            (Source::Registry, None, None, None),
        ] {
            let mut sample = Record::new(-1, Kind::Load, Op::Sample, 0);
            sample.source = source;
            sample.interval_ns = interval;
            sample.cpu_permille = cpu;
            let rows = format!("{}\n{}\n", json!(sample), json!(mark));
            fs::write(root.join("events.jsonl"), rows).unwrap();
            let out = root.join(format!("{source:?}-{interval:?}-{cpu:?}.zip"));
            for output in [None, Some(out.as_path())] {
                let result = run(root, output);
                if let Some(field) = invalid_field {
                    let err = result.unwrap_err();
                    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                    assert!(err.to_string().contains(field), "{err}");
                    assert!(err.to_string().contains("events.jsonl at line 1"), "{err}");
                } else {
                    result.unwrap();
                }
            }
            assert_eq!(out.exists(), invalid_field.is_none());
        }
    }

    #[test]
    fn zero_graph_ids_cannot_become_shared_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let zip = root.join("report.zip");
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-1,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mark = json!(Record::new(0, Kind::Mark, Op::Dropout, 1));
        for (kind, field) in [
            (Kind::Node, "object_id"),
            (Kind::Port, "object_id"),
            (Kind::Link, "object_id"),
            (Kind::Link, "from"),
            (Kind::Link, "to"),
            (Kind::Port, "to"),
            (Kind::Default, "from"),
            (Kind::Default, "to"),
        ] {
            let mut row = json!(Record::new(-1, kind, Op::Change, 42));
            row[field] = json!(0);
            fs::write(root.join("events.jsonl"), format!("{row}\n{mark}")).unwrap();
            for out in [None, Some(zip.as_path())] {
                let err = run(root, out).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                assert!(
                    err.to_string()
                        .contains(&format!("{field} in events.jsonl at line 1"))
                );
            }
            assert!(!zip.exists());
        }
        // A default addition has no graph ID or previous input.
        let mut default = Record::new(-1, Kind::Default, Op::Add, 0);
        default.from = Some(0);
        fs::write(
            root.join("events.jsonl"),
            format!("{}\n{mark}", json!(default)),
        )
        .unwrap();
        assert!(!files(root).unwrap()["timeline.csv"].contains("A1"));
    }

    #[test]
    fn graph_rows_only_share_references_used_by_the_recorded_operation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-7,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mut rows = String::new();
        for (time, kind, op, id) in [
            (-7, Kind::Node, Op::Snapshot, 10),
            (-6, Kind::Port, Op::Add, 11),
            (-5, Kind::Link, Op::Add, 12),
            (-4, Kind::Default, Op::Snapshot, 0),
            (-3, Kind::Default, Op::Remove, 0),
            (-2, Kind::Default, Op::Add, 0),
            (-1, Kind::Default, Op::Change, 0),
        ] {
            let mut row = Record::new(time, kind, op, id);
            row.from = Some(20);
            row.to = Some(10);
            row.state = Some(State::Active);
            writeln!(rows, "{}", json!(row)).unwrap();
        }
        writeln!(
            rows,
            "{}",
            json!(Record::new(0, Kind::Mark, Op::Dropout, 1))
        )
        .unwrap();
        fs::write(root.join("events.jsonl"), rows).unwrap();
        let shared = files(root).unwrap();
        let mut lines = shared["timeline.csv"].lines().skip(1);
        for expected in [
            "node,A1,,,snapshot,,active,",
            "port,A2,,A1,add,,active,",
            "link,A3,A4,A1,add,,active,",
            "default,,,A1,snapshot,,,",
            "default,,A4,,remove,,,",
            "default,,,A1,add,,,",
            "default,,A4,A1,change,,,",
        ] {
            let line = lines.next().unwrap();
            assert!(line.contains(expected), "{line}");
        }
    }

    #[test]
    fn timeline_only_publishes_fields_for_the_event_kind() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-2,0],"stats_available":false,"gaps":1,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mut sample = Record::new(-2, Kind::Load, Op::Sample, 0);
        sample.interval_ns = Some(1000000000);
        sample.cpu_permille = Some(250);
        sample.memory_bytes = Some(4096);
        // Older overflow rows could retain fields from a displaced sample.
        let gap = Record {
            t_ns: -1,
            kind: Kind::Gap,
            op: Op::Overflow,
            source: Source::Control,
            from: Some(20),
            to: Some(21),
            state: Some(crate::recorder::State::Active),
            lost: Some(2),
            ..sample
        };
        sample.from = gap.from;
        sample.to = gap.to;
        sample.state = gap.state;
        sample.lost = Some(99);
        let mark = Record {
            from: gap.from,
            to: gap.to,
            state: gap.state,
            lost: Some(99),
            ..Record::new(0, Kind::Mark, Op::Dropout, 1)
        };
        fs::write(
            root.join("events.jsonl"),
            format!("{}\n{}\n{}\n", json!(sample), json!(gap), json!(mark)),
        )
        .unwrap();
        let shared = files(root).unwrap();
        let mut rows = shared["timeline.csv"].lines().skip(1);
        assert_eq!(
            rows.next().unwrap(),
            "-0.000002,load,,,,sample,,,1000000000,250,4096,"
        );
        assert_eq!(rows.next().unwrap(), "-0.000001,gap,,,,overflow,2,,,,,");
        assert_eq!(rows.next().unwrap(), "0.000000,mark,,,,dropout,,,,,,");
    }

    #[test]
    fn peak_cpu_interval_is_compared_with_the_saved_window() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-500000000,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        let mut sample = Record::new(-100_000_000, Kind::Load, Op::Sample, 0);
        sample.cpu_permille = Some(800);
        for (interval, outside) in [
            (None, false),
            (Some(399_999_999), false),
            (Some(400_000_000), false),
            (Some(400_000_001), true),
            (Some(i64::MAX), true),
        ] {
            sample.interval_ns = interval;
            let rows = format!("{}\n{}\n", json!(sample), json!(mark));
            fs::write(root.join("events.jsonl"), rows).unwrap();
            let report = &files(root).unwrap()["report.md"];
            assert!(report.contains("Highest observed host CPU usage was 80.0%"));
            assert!(
                report.contains("-100.000000 ms on line 2 of timeline.csv"),
                "{report}"
            );
            assert_eq!(
                report.contains("The start time of this CPU sample is unknown."),
                interval.is_none()
            );
            if interval == Some(i64::MAX) {
                assert!(
                    report.contains("over 9223372036854.775807 ms from -9223372036954.775807 ms to -100.000000 ms"),
                    "{report}"
                );
            }
            assert_eq!(
                report.contains("This CPU sample includes time before the saved window."),
                outside,
                "{interval:?}"
            );
        }
    }

    #[test]
    fn cpu_spans_the_mark_only_when_it_includes_time_on_both_sides() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,1000000000],
            "actual_ns":[-500000000,500000000],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        for (end, interval, spans, start) in [
            (0, Some(1), false, Some("-0.000001")),
            (100_000_000, None, false, None),
            (100_000_000, Some(99_999_999), false, Some("0.000001")),
            (100_000_000, Some(100_000_000), false, Some("0.000000")),
            (100_000_000, Some(100_000_001), true, Some("-0.000001")),
            (100_000_000, Some(600_000_000), true, Some("-500.000000")),
            (100_000_000, Some(600_000_001), true, Some("-500.000001")),
            (
                100_000_000,
                Some(i64::MAX),
                true,
                Some("-9223372036754.775807"),
            ),
        ] {
            let mut sample = Record::new(end, Kind::Load, Op::Sample, 0);
            sample.seq = 1;
            sample.cpu_permille = Some(800);
            sample.interval_ns = interval;
            let rows = format!("{}\n{}\n", json!(mark), json!(sample));
            fs::write(root.join("events.jsonl"), rows).unwrap();
            let report = &files(root).unwrap()["report.md"];
            if let Some(start) = start {
                assert!(report.contains(&format!("from {start} ms to ")), "{report}");
            } else {
                assert!(report.contains("The start time of this CPU sample is unknown."));
            }
            assert_eq!(
                report.contains("This CPU sample includes time both before and after the mark."),
                spans,
                "{end}, {interval:?}"
            );

            let extra = "The first CPU reading spanning the mark";
            assert!(!report.contains(extra));
            let peak = Record {
                cpu_permille: Some(950),
                ..Record::new(-200_000_000, Kind::Load, Op::Sample, 0)
            };
            for (source, cpu) in [
                (Source::Host, Some(800)),
                (Source::Host, None),
                (Source::Registry, Some(800)),
            ] {
                let other = Record {
                    source,
                    cpu_permille: cpu,
                    ..sample
                };
                let later = Record {
                    seq: other.seq + 1,
                    ..other
                };
                let rows = [peak, mark, other, later]
                    .map(|row| json!(row).to_string())
                    .join("\n");
                fs::write(root.join("events.jsonl"), rows).unwrap();
                let body = &files(root).unwrap()["report.md"];
                let show = spans && source == Source::Host && cpu.is_some();
                assert_eq!(body.contains(extra), show, "{body}");
                assert_eq!(
                    body.contains("This CPU sample includes time before the saved window."),
                    show && interval.is_some_and(|ns| ns > end + 500_000_000),
                    "{body}"
                );
                if show {
                    assert!(body.contains("95.0% at -200.000000 ms on line 2 of timeline.csv"));
                    assert!(body.contains(&format!(
                        "80.0% from {} ms to 100.000000 ms on line 4 of timeline.csv",
                        start.unwrap()
                    )));
                }
            }
        }
    }

    #[test]
    fn host_load_note_requires_unambiguous_samples() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-2,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        let mut host = Record::new(-2, Kind::Load, Op::Sample, 0);
        host.cpu_permille = Some(250);
        let other = Record {
            t_ns: -1,
            source: Source::Registry,
            ..host
        };
        let same_time_other = Record { seq: 1, ..other };
        let mut memory_only = Record::new(-1, Kind::Load, Op::Sample, 0);
        memory_only.memory_bytes = Some(0);
        let missing = Record::new(-2, Kind::Load, Op::Sample, 0);
        let mut complete = host;
        complete.cpu_permille = Some(0);
        complete.memory_bytes = Some(4096);
        let high = Record {
            t_ns: -1,
            cpu_permille: Some(873),
            interval_ns: Some(1_002_345_678),
            ..host
        };
        let equal = Record {
            t_ns: -1,
            interval_ns: Some(500_000_000),
            ..host
        };
        let higher_memory = Record {
            memory_bytes: Some(8192),
            ..memory_only
        };
        let equal_memory = Record {
            t_ns: -1,
            ..complete
        };
        let same_time = Record { seq: 1, ..host };
        let cpu_zero = Some("0.0% at -0.000002 ms on line 2");
        let cpu_quarter = Some("25.0% at -0.000002 ms on line 2");
        let memory_peak = Some("4096 bytes at -0.000002 ms on line 2");
        for (rows, expected, highest, memory_high, other_line) in [
            (vec![mark], None, None, None, None),
            (vec![other, mark], None, None, None, Some(2)),
            (vec![complete, other, mark], None, None, None, Some(3)),
            (
                vec![complete, other, same_time_other, mark],
                None,
                None,
                None,
                Some(3),
            ),
            (
                vec![memory_only, mark],
                Some((1, 0, 1)),
                None,
                Some("0 bytes at -0.000001 ms on line 2"),
                None,
            ),
            (vec![host, mark], Some((1, 1, 0)), cpu_quarter, None, None),
            (vec![missing, mark], Some((1, 0, 0)), None, None, None),
            (
                vec![complete, mark],
                Some((1, 1, 1)),
                cpu_zero,
                memory_peak,
                None,
            ),
            (
                vec![complete, memory_only, mark],
                Some((2, 1, 2)),
                cpu_zero,
                memory_peak,
                None,
            ),
            (
                vec![complete, equal_memory, mark],
                Some((2, 2, 2)),
                cpu_zero,
                memory_peak,
                None,
            ),
            (
                vec![complete, higher_memory, mark],
                Some((2, 1, 2)),
                cpu_zero,
                Some("8192 bytes at -0.000001 ms on line 3"),
                None,
            ),
            (
                vec![host, high, mark],
                Some((2, 2, 0)),
                Some("87.3% over 1002.345678 ms from -1002.345679 ms to -0.000001 ms on line 3"),
                None,
                None,
            ),
            (
                vec![host, equal, mark],
                Some((2, 2, 0)),
                cpu_quarter,
                None,
                None,
            ),
            (
                vec![complete, same_time, mark],
                Some((2, 2, 1)),
                Some("25.0% at -0.000002 ms on line 3"),
                memory_peak,
                None,
            ),
        ] {
            let mut events = fs::File::create(root.join("events.jsonl")).unwrap();
            let has_samples = rows.iter().any(|row| row.kind == Kind::Load);
            for row in rows {
                writeln!(events, "{}", json!(row)).unwrap();
            }
            drop(events);
            let report = files(root).unwrap();
            let body = &report["report.md"];
            assert_eq!(body.contains("whole host"), expected.is_some());
            assert_eq!(body.contains("No load samples"), !has_samples);
            assert_eq!(
                body.contains("Host peaks are omitted"),
                other_line.is_some(),
                "{body}"
            );
            if let Some(line) = other_line {
                let note = format!(
                    "\n\nHost peaks are omitted. Line {line} of timeline.csv contains the first load sample not marked as host-wide. The load rows show individual readings."
                );
                assert!(body.contains(&note), "{body}");
            }
            assert_eq!(
                body.contains("The start time of this CPU sample is unknown."),
                highest.is_some_and(|reading| !reading.contains(" over ")),
                "{body}"
            );
            assert_eq!(
                body.contains("Highest observed host CPU usage"),
                highest.is_some()
            );
            if let Some(reading) = highest {
                let reading = format!("{reading} of timeline.csv");
                assert!(body.contains(&reading), "{body}");
            }
            assert_eq!(
                body.contains("Highest observed host memory usage"),
                memory_high.is_some()
            );
            if let Some(reading) = memory_high {
                let reading = format!("{reading} of timeline.csv");
                assert!(body.contains(&reading), "{body}");
            }
            if let Some((total, cpu, memory)) = expected {
                assert!(body.contains(&format!("CPU usage was available in {cpu} of {total}")));
                assert!(body.contains(&format!("memory usage in {memory} of {total}")));
            } else {
                assert!(!body.contains("CPU usage was available"));
            }
        }
    }

    #[test]
    fn link_interval_requires_one_ordered_pair_with_known_matching_endpoints() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        let remove = Record {
            from: Some(4),
            to: Some(5),
            ..Record::new(-800_000_000, Kind::Link, Op::Remove, 2)
        };
        let add = Record {
            t_ns: 1,
            object_id: 3,
            op: Op::Add,
            ..remove
        };
        let gap = Record::new(-1, Kind::Gap, Op::Lost, 0);
        let report = |rows: &[Record]| {
            let gaps = rows.iter().filter(|r| r.kind == Kind::Gap).count();
            let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,1000000000],
                "actual_ns":[-800000000,1],"stats_available":false,"gaps":gaps,"stop":"complete"});
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            let mut events = fs::File::create(root.join("events.jsonl")).unwrap();
            for row in rows {
                writeln!(events, "{}", json!(row)).unwrap();
            }
            drop(events);
            files(root).unwrap().remove("report.md").unwrap()
        };
        let pair_lines = "In timeline.csv, the removal is on line";
        let lines = |removed: usize, added: usize| {
            format!(" {pair_lines} {removed} and the addition is on line {added}.")
        };
        for (from, to, endpoints, note) in [
            (Some(4), Some(5), " from A2 to A3", ""),
            (None, Some(5), " to A2", " The link source is unknown."),
            (
                Some(4),
                None,
                " from A2",
                " The link destination is unknown.",
            ),
            (None, None, "", " Both link endpoints are unknown."),
        ] {
            let removed = Record { from, to, ..remove };
            let added = Record { from, to, ..add };
            for (rows, action, position) in [
                ([removed, mark], "removal", "-800.000000 ms on line 2"),
                ([mark, added], "addition", "0.000001 ms on line 3"),
            ] {
                let single = report(&rows);
                let expected =
                    format!("a link {action}{endpoints} at {position} of timeline.csv.{note}\n");
                assert!(single.contains(&expected), "{single}");
                assert!(!single.contains("observed interval"));
                assert!(!single.contains(pair_lines));
            }
        }
        assert!(!report(&[remove, gap, mark]).contains("a link removal from"));
        let near = Record {
            t_ns: -1,
            object_id: 7,
            ..remove
        };
        let compare = " Compare the endpoints to check which links changed.";
        for (from, to, endpoints, note) in [
            (Some(4), Some(5), " from A2 to A3", compare),
            (Some(6), Some(8), " from A5 to A6", compare),
            (
                Some(6),
                None,
                " from A5",
                " The link destination is unknown.",
            ),
            (None, Some(6), " to A5", " The link source is unknown."),
            (None, None, "", " Both link endpoints are unknown."),
        ] {
            let near = Record { from, to, ..near };
            for op in [Op::Add, Op::Remove] {
                let repeated = report(&[remove, near, mark, Record { op, ..add }]);
                let expected = format!(
                    "nearest the mark was the removal of A4{endpoints} at -0.000001 ms on line 3 of timeline.csv.{note}\n"
                );
                assert!(repeated.contains(&expected), "{repeated}");
                assert!(repeated.contains("Use endpoint aliases when available."));
                assert!(!repeated.contains("observed interval"));
                assert!(!repeated.contains(pair_lines));
            }
        }
        assert!(!report(&[remove, gap, mark, add]).contains(pair_lines));
        let earlier_add = Record { t_ns: -2, ..add };
        let change = Record {
            t_ns: 0,
            seq: 1,
            op: Op::Change,
            ..add
        };
        let swapped = Record {
            from: add.to,
            to: add.from,
            ..add
        };
        let repeated = report(&[earlier_add, mark, change, swapped]);
        assert!(
            repeated.contains(
                "nearest the mark was the addition of A1 from A3 to A2 at 0.000001 ms on line 5 of timeline.csv."
            ),
            "{repeated}"
        );
        assert!(
            !report(&[remove, earlier_add, gap, mark, add])
                .contains("nearest the mark was the addition")
        );
        let complete = report(&[remove, mark, add]);
        assert!(complete.contains("1 link removal, 1 addition, 0 gaps."));
        let unknown = report(&[gap, mark]);
        assert!(unknown.contains("0 link removals, 0 additions, 1 gap."));
        assert!(!unknown.contains("At least"));
        assert!(!unknown.contains("lost event count for that row"));
        assert!(!unknown.contains("Gap rows in timeline order"));
        assert!(complete.contains("For links from A2 to A3, the observed interval"));
        assert!(complete.contains("800.000001 ms"));
        assert!(complete.contains("from -800.000000 ms to 0.000001 ms"));
        assert!(complete.contains("notification timing only"));
        assert!(complete.contains(&lines(2, 4)), "{complete}");
        let before = report(&[remove, Record { t_ns: -1, ..add }, mark]);
        assert!(before.contains("from -800.000000 ms to -0.000001 ms"));
        assert!(before.contains(&lines(2, 3)), "{before}");
        assert!(!complete.contains("lost events"));
        let other_source = Record {
            from: Some(6),
            ..add
        };
        let switched = report(&[remove, mark, other_source]);
        assert!(
            switched.contains(
                "The link from A2 to A3 was removed at -800.000000 ms. A link from A5 to A3 was then added at 0.000001 ms."
            ),
            "{switched}"
        );
        assert!(!switched.contains("observed interval"));
        let other_destination = Record { to: Some(6), ..add };
        let redirected = report(&[remove, mark, other_destination]);
        assert!(redirected.contains(
            "The timeline records a link removal from A2 to A3 at -800.000000 ms and a link addition from A2 to A5 at 0.000001 ms."
        ), "{redirected}");
        assert!(!redirected.contains("no subsequent addition"));
        assert!(!redirected.contains("same timestamp"));
        assert!(!redirected.contains("observed interval"));
        assert!(!redirected.contains("was then added"));
        assert!(!complete.contains("was then added"));
        for (first, second) in [(remove, add), (add, remove), (remove, other_source)] {
            let tied = report(&[
                Record { t_ns: -1, ..first },
                Record {
                    t_ns: -1,
                    seq: 1,
                    ..second
                },
                mark,
            ]);
            assert!(tied.contains("same timestamp (-0.000001 ms)"), "{tied}");
            let expected = if first.op == Op::Remove {
                lines(2, 3)
            } else {
                lines(3, 2)
            };
            assert!(tied.contains("order or elapsed time"));
            assert!(tied.contains(&expected), "{tied}");
            assert!(!tied.contains("observed interval"));
            assert!(!tied.contains("was then added"));
        }
        let unknown = |r| Record { from: None, ..r };
        let unrelated = Record {
            to: Some(7),
            ..other_source
        };
        let separate = report(&[remove, mark, unrelated]);
        assert!(
            separate.contains("A2 to A3 at -800.000000 ms"),
            "{separate}"
        );
        assert!(separate.contains("A5 to A6 at 0.000001 ms"));
        assert!(separate.contains("different sources and destinations"));
        let incomplete = "At least one link endpoint is unknown";
        for (removed, added, removed_path, added_path) in [
            (
                (None, Some(5)),
                (Some(4), Some(5)),
                "unknown to A2",
                "A4 to A2",
            ),
            (
                (Some(4), Some(5)),
                (Some(4), None),
                "A2 to A3",
                "A2 to unknown",
            ),
            (
                (None, Some(5)),
                (None, Some(5)),
                "unknown to A2",
                "unknown to A2",
            ),
            (
                (Some(4), None),
                (Some(6), Some(8)),
                "A2 to unknown",
                "A4 to A5",
            ),
            (
                (None, Some(5)),
                (Some(6), None),
                "unknown to A2",
                "A4 to unknown",
            ),
            (
                (None, None),
                (None, None),
                "unknown to unknown",
                "unknown to unknown",
            ),
        ] {
            let body = report(&[
                Record {
                    from: removed.0,
                    to: removed.1,
                    ..remove
                },
                mark,
                Record {
                    from: added.0,
                    to: added.1,
                    ..add
                },
            ]);
            let expected = format!(
                "\n\nThe timeline records a removal ({removed_path}) at -800.000000 ms and an addition ({added_path}) at 0.000001 ms. At least one link endpoint is unknown, so the two events cannot be matched to the same path.{}",
                lines(2, 4)
            );
            assert!(body.contains(&expected), "expected: {expected}\n{body}");
            assert!(!body.contains("observed interval"));
        }
        assert!(!report(&[unknown(remove), gap, mark, add]).contains(incomplete));
        assert!(!report(&[unknown(remove), mark, Record { epoch: 2, ..add }]).contains(incomplete));
        let early_add = Record {
            op: Op::Add,
            ..remove
        };
        let late_remove = Record {
            op: Op::Remove,
            ..add
        };
        let boundary = "different recording epochs";
        for (first, second) in [
            (remove, add),
            (early_add, late_remove),
            (unknown(remove), add),
        ] {
            let later = Record {
                epoch: 874231,
                ..second
            };
            let body = report(&[first, mark, later]);
            assert!(body.contains(boundary), "{body}");
            assert!(body.contains("one continuous monitoring session"));
            let expected = if first.op == Op::Remove {
                lines(2, 4)
            } else {
                lines(4, 2)
            };
            assert!(body.contains(&expected), "{body}");
            assert!(!body.contains("874231"));
            assert!(!body.contains("observed interval"));
            assert!(!report(&[first, gap, mark, later]).contains(boundary));
        }
        assert!(!complete.contains(boundary));
        let reversed = report(&[early_add, mark, late_remove]);
        assert!(reversed.contains(
            "The timeline records the link addition at -800.000000 ms before the removal at 0.000001 ms."
        ), "{reversed}");
        assert!(reversed.contains("no subsequent addition"));
        assert!(reversed.contains(&lines(4, 2)), "{reversed}");
        assert!(!reversed.contains("observed interval"));
        assert!(!reversed.contains("was then added"));
        assert!(!reversed.contains("same timestamp"));
        for rows in [
            vec![
                remove,
                Record {
                    t_ns: remove.t_ns,
                    seq: 1,
                    ..add
                },
                gap,
                mark,
            ],
            vec![
                remove,
                Record {
                    t_ns: remove.t_ns,
                    seq: 1,
                    epoch: 2,
                    ..add
                },
                mark,
            ],
            vec![remove, gap, mark, add],
            vec![remove, gap, mark, other_source],
            vec![unknown(remove), mark, other_source],
            vec![
                remove,
                mark,
                Record {
                    epoch: 2,
                    ..other_source
                },
            ],
            vec![remove, mark, unrelated],
            vec![remove, Record { t_ns: -1, ..add }, mark, other_source],
            vec![remove, gap, mark, other_destination],
            vec![remove, mark, Record { to: None, ..add }],
            vec![
                remove,
                mark,
                Record {
                    epoch: 2,
                    ..other_destination
                },
            ],
            vec![remove, mark, Record { epoch: 2, ..add }],
            vec![unknown(remove), mark, unknown(add)],
            vec![early_add, gap, mark, late_remove],
            vec![
                early_add,
                mark,
                Record {
                    epoch: 2,
                    ..late_remove
                },
            ],
            vec![early_add, Record { t_ns: -1, ..add }, mark, late_remove],
            vec![remove, Record { t_ns: -1, ..remove }, mark, add],
            vec![remove, Record { t_ns: -1, ..add }, mark, add],
        ] {
            let body = report(&rows);
            assert!(!body.contains("a link removal from"), "{rows:?}");
            assert!(!body.contains("no subsequent addition"), "{rows:?}");
            assert!(!body.contains("same timestamp"), "{rows:?}");
            assert!(!body.contains("observed interval"), "{rows:?}");
            assert!(!body.contains("was then added"), "{rows:?}");
        }
    }

    #[test]
    fn report_distinguishes_observed_errors_from_state_on_removal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-1,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        for (kind, op, state, expected) in [
            (Kind::Node, Op::Snapshot, State::Error, true),
            (Kind::Link, Op::Snapshot, State::Error, true),
            (Kind::Node, Op::Snapshot, State::Idle, false),
            (Kind::Link, Op::Add, State::Error, true),
            (Kind::Node, Op::Change, State::Error, true),
            (Kind::Link, Op::Remove, State::Error, false),
            (Kind::Node, Op::Change, State::Idle, false),
            (Kind::Default, Op::Change, State::Error, false),
        ] {
            let mut row = Record::new(-1, kind, op, 2);
            row.state = Some(state);
            let rows = format!("{}\n{}\n", json!(row), json!(mark));
            fs::write(root.join("events.jsonl"), rows).unwrap();
            let report = &files(root).unwrap()["report.md"];
            let snapshot = expected && op == Op::Snapshot;
            assert_eq!(
                report.contains("The snapshot shows an error state"),
                snapshot
            );
            assert_eq!(report.contains("when the error began"), snapshot);
            assert_eq!(
                report.contains("reported an error state"),
                expected && !snapshot
            );
            assert_eq!(report.contains("Check the error rows"), expected);
            assert_eq!(report.contains("A1 at -0.000001 ms"), expected);
        }
    }

    #[test]
    fn active_after_error_requires_continuous_observation_of_the_same_object() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-3,0],"stats_available":false,"gaps":0,"stop":"complete"});
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        for kind in [Kind::Node, Kind::Link] {
            let mut error = Record::new(-3, kind, Op::Snapshot, 123456);
            error.state = Some(State::Error);
            let active = Record {
                t_ns: -1,
                op: Op::Change,
                state: Some(State::Active),
                ..error
            };
            let middle = Record { t_ns: -2, ..active };
            manifest["gaps"] = json!(0);
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            for state in [Some(State::Idle), Some(State::Suspended), None] {
                let rows = [error, Record { state, ..middle }, mark]
                    .map(|r| json!(r).to_string())
                    .join("\n");
                fs::write(root.join("events.jsonl"), rows).unwrap();
                let body = &files(root).unwrap()["report.md"];
                assert!(
                    body.contains("No later active state for A1 was recorded in this window."),
                    "{body}"
                );
                assert!(body.contains("check the current state"));
                assert!(!body.contains("cannot track the same object"), "{body}");
            }
            // Keep the caveat when a later event takes priority in the next check.
            for later in [
                Record::new(-1, Kind::Link, Op::Remove, 99),
                Record::new(-1, Kind::Gap, Op::Lost, 0),
            ] {
                manifest["gaps"] = json!(u64::from(later.kind == Kind::Gap));
                fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
                let rows = [error, middle, later, mark]
                    .map(|r| json!(r).to_string())
                    .join("\n");
                fs::write(root.join("events.jsonl"), rows).unwrap();
                let body = &files(root).unwrap()["report.md"];
                assert!(body.contains("An active state alone cannot confirm that audio resumed."));
                assert!(!body.contains("cannot track the same object"), "{body}");
            }
            let idle = Record {
                state: Some(State::Idle),
                ..middle
            };
            let replaced = Record {
                generation: 2,
                ..active
            };
            let gap = Record {
                seq: 1,
                ..Record::new(-1, Kind::Gap, Op::Lost, 0)
            };
            manifest["gaps"] = json!(1);
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            let rows = [error, idle, replaced, gap, mark]
                .map(|r| json!(r).to_string())
                .join("\n");
            fs::write(root.join("events.jsonl"), rows).unwrap();
            let body = &files(root).unwrap()["report.md"];
            assert!(
                body.contains(
                    " Starting at line 4 of timeline.csv, the recording cannot track the same object continuously after the error."
                ),
                "{body}"
            );
            assert_eq!(body.matches("cannot track the same object").count(), 1);
            for (row, expected) in [
                (middle, Some(("-0.000002", 3))),
                (
                    Record {
                        object_id: 99,
                        ..middle
                    },
                    Some(("-0.000001", 4)),
                ),
                (
                    Record {
                        state: Some(State::Idle),
                        ..middle
                    },
                    Some(("-0.000001", 4)),
                ),
                (
                    Record {
                        op: Op::Remove,
                        ..middle
                    },
                    None,
                ),
                (
                    Record {
                        generation: 2,
                        ..middle
                    },
                    None,
                ),
                (
                    Record {
                        generation: 2,
                        op: Op::Remove,
                        ..middle
                    },
                    None,
                ),
                (
                    Record {
                        op: Op::Add,
                        ..middle
                    },
                    None,
                ),
                (Record { epoch: 2, ..middle }, None),
                (Record::new(-2, Kind::Gap, Op::Lost, 0), None),
            ] {
                manifest["gaps"] = json!(u64::from(row.kind == Kind::Gap));
                fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
                let rows = [error, row, active, mark]
                    .map(|r| json!(r).to_string())
                    .join("\n");
                fs::write(root.join("events.jsonl"), rows).unwrap();
                let body = &files(root).unwrap()["report.md"];
                assert_eq!(
                    body.contains("The first subsequent active state for A1 was recorded"),
                    expected.is_some(),
                    "{row:?}"
                );
                if let Some((time, line)) = expected {
                    assert!(body.contains(&format!(
                        "The first subsequent active state for A1 was recorded at {time} ms on line {line} of timeline.csv."
                    )));
                }
                assert_eq!(
                    body.matches("An active state alone cannot confirm that audio resumed.")
                        .count(),
                    usize::from(expected.is_some()),
                    "{row:?}"
                );
                assert!(!body.contains("No later active state"), "{row:?}");
                if row.op == Op::Change
                    && (row.generation != error.generation || row.epoch != error.epoch)
                {
                    assert!(
                        body.contains("Check the error rows in timeline.csv against the mark.")
                    );
                }
                let removed = row.op == Op::Remove && row.generation == error.generation;
                let tracking_broken = expected.is_none() && !removed;
                assert_eq!(
                    body.contains(
                        " Starting at line 3 of timeline.csv, the recording cannot track the same object continuously after the error."
                    ),
                    tracking_broken,
                    "{row:?}"
                );
                assert_eq!(
                    body.matches("cannot track the same object").count(),
                    usize::from(tracking_broken),
                    "{row:?}"
                );
                assert_eq!(
                    body.contains("A1 left the monitored path at -0.000002 ms"),
                    removed,
                    "{row:?}"
                );
                if removed {
                    assert!(body.contains(
                        "A1 left the monitored path at -0.000002 ms on line 3 of timeline.csv before any active state was observed after the error."
                    ));
                    assert!(!body.contains("follow the same object"));
                }
                assert!(!body.contains("123456"));
            }
        }
    }

    #[test]
    fn first_path_error_identifies_the_role_without_exposing_ids() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        for (kind, target, label) in [
            (Kind::Node, Some(987654), "the target node"),
            (Kind::Node, Some(987655), "an upstream node"),
            (Kind::Node, None, "a node"),
            (Kind::Link, Some(987655), "a link"),
        ] {
            let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
                "actual_ns":[-1,0],"stats_available":false,"gaps":0,"stop":"complete","target_object_id":target});
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            let mut row = Record::new(-1, kind, Op::Change, 987654);
            row.state = Some(State::Error);
            fs::write(
                root.join("events.jsonl"),
                format!("{}\n{}", json!(row), json!(mark)),
            )
            .unwrap();
            let report = &files(root).unwrap()["report.md"];
            assert!(
                report.contains(&format!(
                    "{label} A1 at -0.000001 ms on line 2 of timeline.csv"
                )),
                "{report}"
            );
            assert!(!report.contains("98765"));
        }
    }

    #[test]
    fn first_path_error_uses_the_existing_timeline_alias() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-3,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mut link = Record::new(-3, Kind::Link, Op::Add, 42);
        link.from = Some(987654);
        let later = Record {
            t_ns: -1,
            state: Some(State::Error),
            op: Op::Change,
            ..link
        };
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        for op in [Op::Snapshot, Op::Change] {
            let mut node = Record::new(-2, Kind::Node, op, 987654);
            node.state = Some(State::Error);
            let rows = [link, node, later, mark]
                .map(|r| json!(r).to_string())
                .join("\n");
            fs::write(root.join("events.jsonl"), rows).unwrap();
            let shared = files(root).unwrap();
            let row = shared["timeline.csv"].lines().nth(2).unwrap();
            assert!(row.starts_with("-0.000002,node,A2,"), "{row}");
            let report = &shared["report.md"];
            assert!(
                report.contains("A2 at -0.000002 ms on line 3 of timeline.csv"),
                "{report}"
            );
            assert!(!report.contains("987654"));
        }
    }

    #[test]
    fn default_additions_and_removals_use_only_resolved_timeline_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-2,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let node = Record::new(-2, Kind::Node, Op::Snapshot, 42);
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        for (op, id, expected) in [
            (
                Op::Add,
                Some(874231),
                "The default input reference to A2 was added.",
            ),
            (
                Op::Remove,
                Some(874231),
                "The default input reference to A2 was removed.",
            ),
            (Op::Add, None, "The default input reference was added."),
            (Op::Remove, None, "The default input reference was removed."),
        ] {
            let mut update = Record::new(-1, Kind::Default, op, 0);
            if op == Op::Add {
                update.to = id;
            } else {
                update.from = id;
            }
            let rows = format!("{}\n{}\n{}\n", json!(node), json!(update), json!(mark));
            fs::write(root.join("events.jsonl"), rows).unwrap();
            let shared = files(root).unwrap();
            assert!(shared["report.md"].contains(expected), "{expected}");
            assert_eq!(
                shared["report.md"]
                    .contains("The recording does not identify the referenced node."),
                id.is_none(),
                "{expected}"
            );
            assert!(!shared["report.md"].contains("874231"));
            assert_eq!(shared["timeline.csv"].contains("A2"), id.is_some());
        }
    }

    #[test]
    fn unresolved_default_updates_report_only_the_known_side() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-1,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        for (from, to, expected) in [
            (
                Some(874231),
                None,
                "The previous reference was A1. The new reference is unresolved.",
            ),
            (
                None,
                Some(874231),
                "The previous reference is unresolved. The new reference is A1.",
            ),
            (
                None,
                None,
                "Neither default input reference could be resolved.",
            ),
        ] {
            let update = Record {
                from,
                to,
                ..Record::new(-1, Kind::Default, Op::Change, 0)
            };
            fs::write(
                root.join("events.jsonl"),
                format!("{}\n{}\n", json!(update), json!(mark)),
            )
            .unwrap();
            let report = &files(root).unwrap()["report.md"];
            assert!(report.contains(expected), "{report}");
            assert!(!report.contains("874231"));
            assert!(!report.contains("changed from"));
            assert!(report.contains("do not establish which input"));
        }
    }

    #[test]
    fn nearest_default_update_uses_mark_relative_time_and_prefers_earlier_ties() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,1000000000],
            "actual_ns":[-1000000000,1000000000],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let before = Record {
            from: Some(874231),
            to: Some(874232),
            ..Record::new(-500_000_000, Kind::Default, Op::Change, 0)
        };
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        for (time, next, expected, line, switched) in [
            (1, None, "0.000001", 4, false),
            (1, before.to, "0.000001", 4, false),
            (500_000_000, None, "-500.000000", 2, true),
            (500_000_000, before.to, "-500.000000", 2, true),
            (900_000_000, None, "-500.000000", 2, true),
        ] {
            let after = Record {
                from: before.to,
                to: next,
                ..Record::new(time, Kind::Default, Op::Change, 0)
            };
            let rows = format!("{}\n{}\n{}\n", json!(before), json!(mark), json!(after));
            fs::write(root.join("events.jsonl"), rows).unwrap();
            let report = &files(root).unwrap()["report.md"];
            assert_eq!(
                report.contains("The default input reference changed from"),
                switched
            );
            assert_eq!(
                report.contains(
                    "The default input reference pointed to A2 both before and after this update."
                ),
                !switched && next == before.to,
                "{report}"
            );
            assert!(!report.contains("87423"));
            assert!(
                report.contains(&format!(
                    "nearest the mark was at {expected} ms on line {line} of timeline.csv"
                )),
                "{report}"
            );
            assert!(
                !report.contains("the reference mark in the CSV"),
                "{report}"
            );
        }
    }

    #[test]
    fn tied_default_updates_are_counted_relative_to_the_selected_mark() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":2,"requested_ns":[-1000000000,0],
            "actual_ns":[0,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let first = Record::new(0, Kind::Mark, Op::Dropout, 1);
        let selected = Record::new(0, Kind::Mark, Op::Dropout, 2);
        let default = |op| Record::new(0, Kind::Default, op, 0);
        let snapshot = default(Op::Snapshot);
        let updates = [default(Op::Remove), default(Op::Add), default(Op::Change)];
        for total in 1..=updates.len() {
            for before in 0..=total {
                let mut rows = vec![first, snapshot];
                rows.extend(&updates[..before]);
                rows.push(selected);
                rows.extend(&updates[before..total]);
                rows.push(snapshot);
                let mut events = fs::File::create(root.join("events.jsonl")).unwrap();
                for (seq, mut row) in rows.into_iter().enumerate() {
                    row.seq = seq as u64;
                    writeln!(events, "{}", json!(row)).unwrap();
                }
                drop(events);
                let report = &files(root).unwrap()["report.md"];
                let (line, side) = if before == 0 {
                    (5, "after")
                } else {
                    (4, "before")
                };
                assert!(
                    report.contains(&format!(
                        "on line {line} of timeline.csv. This row appears {side} the reference mark in the CSV. The default input reference was removed."
                    )),
                    "{report}"
                );
                if total == 1 {
                    assert!(report.contains("1 update to the default input reference"));
                    assert!(!report.contains("Updates in timeline order"));
                } else {
                    assert!(
                        report.contains(&format!(
                            "Updates in timeline order ({before} before the reference mark, {} after)",
                            total - before
                        )),
                        "{report}"
                    );
                }
            }
        }
    }

    #[test]
    fn report_only_suggests_inspecting_link_rows_when_present() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-2,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        for op in [Op::Snapshot, Op::Change, Op::Add] {
            for kind in [Kind::Node, Kind::Link] {
                let first = Record::new(-2, kind, op, 2);
                let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
                let update = Record::new(-1, Kind::Default, Op::Change, 0);
                for rows in [vec![first, mark], vec![first, update, mark]] {
                    let input = rows
                        .iter()
                        .map(|r| json!(r).to_string())
                        .collect::<Vec<_>>()
                        .join("\n");
                    fs::write(root.join("events.jsonl"), input).unwrap();
                    let body = &files(root).unwrap()["report.md"];
                    for step in [
                        "run `naberius doctor`",
                        "replace `NUMBER`",
                        "current `serial`",
                        "naberius doctor --target serial:NUMBER",
                    ] {
                        assert_eq!(body.contains(step), kind == Kind::Node, "{step}: {body}");
                    }
                    assert_eq!(
                        body.contains("link states") || body.contains("link rows near"),
                        kind == Kind::Link,
                        "{body}"
                    );
                }
            }
        }
    }

    #[test]
    fn report_guidance_follows_the_observed_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        let removed = Record::new(-2, Kind::Link, Op::Remove, 2);
        let gap = Record::new(-1, Kind::Gap, Op::Lost, 0);
        let default = |time, op| Record::new(time, Kind::Default, op, 0);
        let change = default(-1, Op::Change);
        let no_removal = "No link removal was recorded";
        let error = Record {
            state: Some(State::Error),
            ..Record::new(-2, Kind::Node, Op::Change, 2)
        };
        for (rows, gaps, updates, expected) in [
            (vec![mark], 0, 0, no_removal),
            (vec![default(-2, Op::Snapshot), mark], 0, 0, no_removal),
            (vec![change, mark], 0, 1, no_removal),
            (
                vec![default(-2, Op::Remove), default(-1, Op::Add), mark],
                0,
                2,
                no_removal,
            ),
            (vec![error, change, mark], 0, 1, "Check the error rows"),
            (vec![removed, mark], 0, 0, "Compare the removed link"),
            (
                vec![default(-2, Op::Add), default(-1, Op::Remove), mark],
                0,
                2,
                no_removal,
            ),
            (
                vec![removed, change, mark],
                0,
                1,
                "Compare the removed link",
            ),
            (vec![removed, gap, mark], 1, 0, "Check the gap rows"),
            (
                vec![default(-2, Op::Change), gap, mark],
                1,
                1,
                "Check the gap rows",
            ),
        ] {
            let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
                "actual_ns":[-2,0],"stats_available":false,"gaps":gaps,"stop":"complete"});
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            let mut events = fs::File::create(root.join("events.jsonl")).unwrap();
            for row in rows {
                writeln!(events, "{}", json!(row)).unwrap();
            }
            drop(events);
            let shared = files(root).unwrap();
            let report = &shared["report.md"];
            assert!(report.contains(expected), "{expected}");
            assert_eq!(report.contains("gap row nearest the mark"), gaps > 0);
            assert_eq!(report.contains("how long each gap lasted"), gaps > 0);
            assert!(!report.contains("if a gap overlaps"));
            if gaps > 0 {
                assert!(!report.contains("Start monitoring earlier"));
            }
            assert_eq!(
                report.contains("follows the default input"),
                updates > 0 && expected == no_removal,
                "{report}"
            );
            let note = "to the default input reference";
            if updates == 0 {
                assert!(!report.contains(note));
            } else {
                let count = if updates == 1 {
                    "1 update"
                } else {
                    "2 updates"
                };
                assert!(report.contains(&format!("{count} {note}.")));
                assert!(report.contains("do not establish which input"));
            }
        }
    }

    #[test]
    fn node_roles_do_not_expose_local_ids_or_guess_legacy_roles() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-2,0],"stats_available":false,"gaps":0,"stop":"complete"});
        let mut events = fs::File::create(root.join("events.jsonl")).unwrap();
        for row in [
            Record::new(-2, Kind::Node, Op::Snapshot, 987654),
            Record::new(-1, Kind::Node, Op::Remove, 987655),
            Record::new(0, Kind::Mark, Op::Dropout, 1),
        ] {
            writeln!(events, "{}", json!(row)).unwrap();
        }
        drop(events);
        let path = root.join("manifest.json");
        fs::write(&path, manifest.to_string()).unwrap();
        let legacy = files(root).unwrap();
        assert!(!legacy["report.md"].contains("mark 1 of 1"));
        assert!(
            legacy["timeline.csv"]
                .lines()
                .skip(1)
                .all(|line| line.ends_with(','))
        );

        manifest["target_object_id"] = Value::Null;
        fs::write(&path, manifest.to_string()).unwrap();
        assert_eq!(files(root).unwrap(), legacy);

        manifest["target_object_id"] = json!(987655);
        fs::write(&path, manifest.to_string()).unwrap();
        let shared = files(root).unwrap();
        let roles: Vec<_> = shared["timeline.csv"]
            .lines()
            .map(|line| line.rsplit(',').next().unwrap())
            .collect();
        assert_eq!(roles, ["role", "upstream", "target", ""]);
        assert!(shared.values().all(|body| !body.contains("98765")));
    }

    #[test]
    fn overflow_guidance_only_suggests_shortening_the_affected_side_when_possible() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        for (time, op, lost, before, after, option) in [
            (-1, Op::Overflow, Some(2), 30, 10, Some("--before")),
            (1, Op::Overflow, Some(2), 30, 10, Some("--after")),
            (-1, Op::Overflow, Some(2), 1, 10, None),
            (1, Op::Overflow, Some(2), 30, 1, None),
            (0, Op::Overflow, Some(2), 30, 10, None),
            (1, Op::Overflow, None, 30, 10, None),
            (-1, Op::Lost, Some(2), 30, 10, None),
        ] {
            let manifest = json!({"schema_version":1,"mark_id":1,
                "requested_ns":[-before * 1_000_000_000i64,after * 1_000_000_000i64],
                "actual_ns":[-1,1],"stats_available":false,"gaps":1,"stop":"complete"});
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            let mut gap = Record::new(time, Kind::Gap, op, 0);
            gap.lost = lost;
            gap.seq = 1;
            let mut rows = [mark, gap];
            rows.sort_by_key(|r| r.t_ns);
            fs::write(
                root.join("events.jsonl"),
                format!("{}\n{}\n", json!(rows[0]), json!(rows[1])),
            )
            .unwrap();
            let report = &files(root).unwrap()["report.md"];
            for flag in ["--before", "--after"] {
                assert_eq!(report.contains(flag), option == Some(flag), "{report}");
            }
        }
    }

    #[test]
    fn tied_gap_rows_are_counted_relative_to_the_selected_mark() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let first = Record::new(0, Kind::Mark, Op::Dropout, 1);
        let selected = Record::new(0, Kind::Mark, Op::Dropout, 2);
        let gap = Record::new(0, Kind::Gap, Op::Overflow, 0);
        for (gaps, before) in [(1, 0), (1, 1), (2, 0), (2, 1), (2, 2)] {
            let manifest = json!({"schema_version":1,"mark_id":2,"requested_ns":[-1000000000,0],
                "actual_ns":[0,0],"stats_available":false,"gaps":gaps,"stop":"complete"});
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            let mut rows = vec![first];
            rows.resize(1 + gaps, gap);
            rows.insert(1 + before, selected);
            let mut events = fs::File::create(root.join("events.jsonl")).unwrap();
            for (seq, mut row) in rows.into_iter().enumerate() {
                row.seq = seq as u64;
                writeln!(events, "{}", json!(row)).unwrap();
            }
            drop(events);
            let output = files(root).unwrap();
            let report = &output["report.md"];
            assert!(
                report.contains(&format!(
                    "mark 2 of 2 in timeline.csv (line {})",
                    before + 3
                )),
                "{report}"
            );
            let first_gap = output["timeline.csv"]
                .lines()
                .position(|line| line.contains(",gap,"))
                .unwrap()
                + 1;
            let side = if before == 0 { "after" } else { "before" };
            assert!(
                report.contains(&format!(
                    "on line {first_gap} of timeline.csv. This row appears {side} the reference mark in the CSV."
                )),
                "{report}"
            );
            assert_eq!(
                report.contains(&format!(
                    "Gap rows in timeline order ({before} before the reference mark, {} after)",
                    gaps - before
                )),
                gaps > 1,
                "{report}"
            );
        }
    }

    #[test]
    fn report_locates_the_nearest_gap_row_and_prefers_earlier_ties() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,1000000000],
            "actual_ns":[-1000000000,1000000000],"stats_available":false,"gaps":2,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mut before = Record::new(-2, Kind::Gap, Op::Overflow, 0);
        before.lost = Some(7);
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        for (time, expected, op, lost, nearest) in [
            (0, "0.000000", "lost", Some(0), "0"),
            (1, "0.000001", "lost", None, "unknown"),
            (2, "-0.000002", "overflow", Some(3), "7"),
            (3, "-0.000002", "overflow", None, "7"),
        ] {
            let mut after = Record::new(time, Kind::Gap, Op::Lost, 0);
            after.seq = 1;
            after.lost = lost;
            let rows = format!("{}\n{}\n{}\n", json!(before), json!(mark), json!(after));
            fs::write(root.join("events.jsonl"), rows).unwrap();
            let report = &files(root).unwrap()["report.md"];
            let line = if time < 2 { 4 } else { 2 };
            assert!(
                report.contains(&format!("on line {line} of timeline.csv")),
                "{report}"
            );
            assert!(
                report.contains(&format!("The lost event count for that row is {nearest}.")),
                "{report}"
            );
            assert!(
                report.contains(&format!(
                    "gap row nearest the mark is at {expected} ms (`{op}`)"
                )),
                "{report}"
            );
            assert_eq!(
                report.contains("the reference mark in the CSV"),
                time == 0,
                "{report}"
            );
        }
    }

    #[test]
    fn report_totals_lost_events_only_when_all_counts_are_known() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-2,0],"stats_available":false,"gaps":2,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mut first = Record::new(-2, Kind::Gap, Op::Overflow, 0);
        first.lost = Some(42);
        let mut second = Record::new(-1, Kind::Gap, Op::Overflow, 0);
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        for (count, expected) in [
            (None, "unknown"),
            (Some(3), "45"),
            (Some(u64::MAX), "18446744073709551657"),
        ] {
            second.lost = count;
            let rows = format!("{}\n{}\n{}\n", json!(first), json!(second), json!(mark));
            fs::write(root.join("events.jsonl"), rows).unwrap();
            let report = &files(root).unwrap()["report.md"];
            assert!(report.contains("2 gaps"));
            assert!(report.contains("Gap rows by operation (`overflow` 2, `lost` 0)"));
            assert!(report.contains(&format!("The total number of lost events is {expected}.")));
            assert_eq!(
                report.contains("At least 42 events were lost."),
                count.is_none()
            );
        }
    }

    #[test]
    fn report_rejects_unrelated_operations_on_gap_and_graph_rows() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        let zip = root.join("report.zip");
        for (kind, op) in [
            (Kind::Link, Op::Dropout),
            (Kind::Node, Op::Sample),
            (Kind::Port, Op::Lost),
            (Kind::Default, Op::Start),
            (Kind::Gap, Op::Add),
            (Kind::Gap, Op::Dropout),
            (Kind::Gap, Op::Sample),
        ] {
            let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
                "actual_ns":[-1,0],"stats_available":false,"gaps":u64::from(kind == Kind::Gap),"stop":"complete"});
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            let row = Record::new(-1, kind, op, 0);
            let rows = format!("{}\n{}\n", json!(row), json!(mark));
            fs::write(root.join("events.jsonl"), rows).unwrap();
            for out in [None, Some(zip.as_path())] {
                let err = run(root, out).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                assert!(err.to_string().contains("events.jsonl at line 1"));
            }
            assert!(!zip.exists());
        }
    }

    #[test]
    fn gap_count_matches_rows_even_when_the_loss_size_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        let mut overflow = Record::new(-1, Kind::Gap, Op::Overflow, 0);
        overflow.lost = Some(1);
        let lost = Record::new(-2, Kind::Gap, Op::Lost, 0);
        let mut events = fs::File::create(root.join("events.jsonl")).unwrap();
        for row in [lost, overflow, mark] {
            writeln!(events, "{}", json!(row)).unwrap();
        }
        drop(events);
        let zip = root.join("report.zip");
        for gaps in [0, 3, 2] {
            let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
                "actual_ns":[-2,0],"stats_available":false,"gaps":gaps,"stop":"complete"});
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            let preview = run(root, None);
            let export = run(root, Some(&zip));
            assert_eq!(zip.exists(), gaps == 2);
            if gaps == 2 {
                let result = preview.unwrap();
                let body = result["files"]["report.md"].as_str().unwrap();
                assert!(body.contains("Gap rows by operation (`overflow` 1, `lost` 1)"));
                assert!(body.contains("unknown. At least 1 event was lost."));
                export.unwrap();
                continue;
            }
            for result in [preview, export] {
                let err = result.unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                assert_eq!(
                    err.to_string(),
                    format!(
                        "Gap row counts differ. The gaps field in manifest.json is {gaps} and the count in events.jsonl is 2. Check that both files are complete and belong together."
                    )
                );
            }
        }
    }

    #[test]
    fn report_rejects_extra_rows_before_decoding_them() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[0,0],"stats_available":false,"gaps":crate::recorder::LIMIT - 1,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mut rows =
            std::io::BufWriter::new(fs::File::create(root.join("events.jsonl")).unwrap());
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        writeln!(rows, "{}", json!(mark)).unwrap();
        let mut gap = Record::new(0, Kind::Gap, Op::Lost, 0);
        for seq in 1..crate::recorder::LIMIT as u64 {
            gap.seq = seq;
            serde_json::to_writer(&mut rows, &gap).unwrap();
            writeln!(rows).unwrap();
        }
        rows.flush().unwrap();
        assert!(files(root).is_ok());
        rows.write_all(b"\xff").unwrap();
        rows.flush().unwrap();
        let zip = root.join("report.zip");
        for output in [None, Some(zip.as_path())] {
            let error = run(root, output).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                error.to_string(),
                "events.jsonl exceeds the limit of 65536 events per mark. Line 65537 is the first extra line. Use the original manifest.json and events.jsonl from the same saved mark."
            );
            assert!(!zip.exists());
        }
    }

    #[test]
    fn report_requires_strict_time_and_sequence_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,1000000000],
            "actual_ns":[-1,1],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mut mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        mark.seq = 2;
        let before = Some(
            "Event outside the capture window in events.jsonl at line 2. t_ns is earlier than actual_ns[0] in manifest.json.",
        );
        let after = Some(
            "Event outside the capture window in events.jsonl at line 2. t_ns is later than actual_ns[1] in manifest.json.",
        );
        let earlier = Some(
            "Out-of-order event in events.jsonl at line 2. t_ns is earlier than on the previous line.",
        );
        let decreased = Some(
            "Out-of-order event in events.jsonl at line 2. At the same t_ns, seq must increase. It decreased from the previous line.",
        );
        let repeated = Some(
            "Out-of-order event in events.jsonl at line 2. This row repeats the previous line's t_ns and seq.",
        );
        for (time, seq, error) in [
            (-2, 3, before),
            (2, 3, after),
            (-1, 3, earlier),
            (0, 1, decreased),
            (0, 2, repeated),
            (0, 3, None),
            (1, 1, None),
        ] {
            let zip = root.join(format!("{time}-{seq}.zip"));
            let mut change = Record::new(time, Kind::Default, Op::Change, 0);
            change.seq = seq;
            fs::write(
                root.join("events.jsonl"),
                format!("{}\n{}\n", json!(mark), json!(change)),
            )
            .unwrap();
            for output in [None, Some(zip.as_path())] {
                let result = run(root, output);
                if let Some(message) = error {
                    let err = result.unwrap_err();
                    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                    assert_eq!(err.to_string(), message);
                } else {
                    result.unwrap();
                }
            }
            assert_eq!(zip.exists(), error.is_none());
        }
    }

    #[test]
    fn trial_aliases_are_independent_of_graph_ids() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-4,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let trial = |t, op, id| Record {
            trial_id: Some(id),
            ..Record::new(t, Kind::Trial, op, 42)
        };
        let rows = [
            trial(-4, Op::Start, 42),
            Record::new(-3, Kind::Node, Op::Add, 42),
            trial(-2, Op::Stop, 42),
            trial(-1, Op::Start, 43),
            Record {
                seq: 1,
                ..Record::new(-1, Kind::Trial, Op::Stop, 43)
            },
            Record::new(0, Kind::Mark, Op::Dropout, 1),
        ];
        let mut events = fs::File::create(root.join("events.jsonl")).unwrap();
        for row in rows {
            writeln!(events, "{}", json!(row)).unwrap();
        }
        drop(events);
        let csv = files(root).unwrap().remove("timeline.csv").unwrap();
        assert!(csv.contains(",trial,T1,,,start,"), "{csv}");
        assert!(csv.contains(",node,A1,,,add,"));
        assert!(csv.contains(",trial,T1,,,stop,"));
        assert!(csv.contains(",trial,T2,,,start,"));
        assert!(csv.contains(",trial,T2,,,stop,"));
    }

    #[test]
    fn trial_rows_only_accept_trial_phases() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[-1,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        let zip = root.join("report.zip");
        for op in [Op::Start, Op::Stop, Op::Dropout, Op::Sample, Op::Remove] {
            let mut trial = Record::new(-1, Kind::Trial, op, 2);
            trial.trial_id = Some(2);
            let rows = format!("{}\n{}\n", json!(trial), json!(mark));
            fs::write(root.join("events.jsonl"), rows).unwrap();
            if matches!(op, Op::Start | Op::Stop) {
                run(root, None).unwrap();
                continue;
            }
            for out in [None, Some(zip.as_path())] {
                let err = run(root, out).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                assert!(err.to_string().contains("events.jsonl at line 1"));
                assert!(err.to_string().contains("start or stop"));
            }
            assert!(!zip.exists());
        }
    }

    #[test]
    fn every_mark_requires_a_unique_positive_id_and_dropout_operation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,1000000000],
            "actual_ns":[0,2],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        let other = Record::new(1, Kind::Mark, Op::Dropout, 993811);
        let zip = root.join("report.zip");
        for (id, op, reason) in [
            (
                993811,
                Op::Dropout,
                Some(
                    "Found a duplicate object_id among marks. The first mark with this ID is on line 2.",
                ),
            ),
            (0, Op::Dropout, Some("positive object_id")),
            (3, Op::Add, Some("dropout")),
            (1, Op::Dropout, Some("t_ns")),
            (3, Op::Dropout, None),
        ] {
            let last = Record::new(2, Kind::Mark, op, id);
            let rows = format!("{}\n{}\n{}\n", json!(mark), json!(other), json!(last));
            fs::write(root.join("events.jsonl"), rows).unwrap();
            for output in [None, Some(zip.as_path())] {
                let result = run(root, output);
                if let Some(reason) = reason {
                    let err = result.unwrap_err();
                    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                    let message = err.to_string();
                    assert!(message.contains("events.jsonl at line 3"), "{message}");
                    assert!(message.contains(reason), "{message}");
                    assert!(!message.contains("993811"));
                } else {
                    result.unwrap();
                }
            }
            assert_eq!(zip.exists(), reason.is_none());
        }
    }

    #[test]
    fn duplicate_reference_mark_locates_both_rows_without_echoing_the_id() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let zip = root.join("report.zip");
        let manifest = json!({"schema_version":1,"mark_id":993811,"requested_ns":[-1000000000,0],
            "actual_ns":[0,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let node = Record::new(0, Kind::Node, Op::Snapshot, 1);
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 993811);
        let mut rows = String::new();
        for (seq, mut row) in (1..).zip([node, node, mark, node, mark]) {
            row.seq = seq;
            writeln!(rows, "{}", json!(row)).unwrap();
        }
        fs::write(root.join("events.jsonl"), rows).unwrap();
        for output in [None, Some(zip.as_path())] {
            let err = run(root, output).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                err.to_string(),
                "Invalid mark in events.jsonl at line 5. Found a duplicate object_id among marks. The first mark with this ID is on line 3."
            );
            assert!(!zip.exists());
        }
    }

    #[test]
    fn distinguish_empty_event_files_from_captures_without_marks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let zip = root.join("report.zip");
        let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
            "actual_ns":[0,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let node = Record::new(0, Kind::Node, Op::Snapshot, 993811);
        for (rows, reason) in [
            (String::new(), "events.jsonl is empty"),
            (
                json!(node).to_string(),
                "events.jsonl contains no mark rows",
            ),
        ] {
            fs::write(root.join("events.jsonl"), rows).unwrap();
            for out in [None, Some(zip.as_path())] {
                let err = run(root, out).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                let message = err.to_string();
                assert!(message.contains(reason), "{message}");
                assert!(message.contains("fully saved or copied"));
                assert!(!message.contains("993811"));
                assert!(!zip.exists());
            }
        }
    }

    #[test]
    fn capture_mismatches_identify_the_field_without_echoing_local_ids() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let zip = root.join("report.zip");
        let node = Record::new(0, Kind::Node, Op::Snapshot, 1);
        let mark = |id| Record::new(0, Kind::Mark, Op::Dropout, id);
        let mismatch = |line: usize| {
            format!(
                "No mark in events.jsonl matches mark_id in manifest.json. The first mark is on line {line} of events.jsonl. Check that both files came from the same saved mark."
            )
        };
        for (records, id, gaps, expected) in [
            (vec![mark(993811)], 987654, 0, Some(mismatch(1))),
            (
                vec![node, mark(993813), mark(993812)],
                987654,
                0,
                Some(mismatch(2)),
            ),
            (vec![mark(993811)], 993811, 1, None),
        ] {
            let mut rows = String::new();
            for (seq, mut row) in (1..).zip(records) {
                row.seq = seq;
                writeln!(rows, "{}", json!(row)).unwrap();
            }
            fs::write(root.join("events.jsonl"), rows).unwrap();
            let manifest = json!({"schema_version":1,"mark_id":id,"requested_ns":[-1000000000,0],
                "actual_ns":[0,0],"stats_available":false,"gaps":gaps,"stop":"complete"});
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            for out in [None, Some(zip.as_path())] {
                let err = run(root, out).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                let message = err.to_string();
                if let Some(expected) = &expected {
                    assert_eq!(&message, expected);
                } else {
                    for name in ["manifest.json", "events.jsonl", "gaps"] {
                        assert!(message.contains(name), "{message}");
                    }
                }
                assert!(!message.contains("99381") && !message.contains("987654"));
            }
            assert!(!zip.exists());
        }
    }

    #[test]
    fn simultaneous_marks_use_timeline_order_without_sharing_local_ids() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":993811,"requested_ns":[-1000000000,0],
            "actual_ns":[0,0],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mut rows = String::new();
        for (seq, id) in [(1, 993810), (2, 993811), (3, 993812)] {
            let mut mark = Record::new(0, Kind::Mark, Op::Dropout, id);
            mark.seq = seq;
            writeln!(rows, "{}", json!(mark)).unwrap();
        }
        fs::write(root.join("events.jsonl"), rows).unwrap();
        let shared = files(root).unwrap();
        assert!(shared["report.md"].contains("mark 2 of 3 in timeline.csv (line 3)"));
        assert!(shared.values().all(|body| !body.contains("99381")));
    }

    #[test]
    fn overlapping_marks_must_not_reuse_the_window_mark_id() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":2,"requested_ns":[-1000000000,1000000000],
            "actual_ns":[-1,1],"stats_available":false,"gaps":0,"stop":"complete"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 2);
        let zip = root.join("report.zip");
        for (time, id) in [(-1, 2), (0, 2), (1, 2), (-1, 1), (0, 3), (1, 3)] {
            let other = Record::new(time, Kind::Mark, Op::Dropout, id);
            let mut rows = if time < 0 {
                [other, mark]
            } else {
                [mark, other]
            };
            rows[1].seq = 1;
            fs::write(
                root.join("events.jsonl"),
                format!("{}\n{}\n", json!(rows[0]), json!(rows[1])),
            )
            .unwrap();
            assert_eq!(run(root, None).is_ok(), id != 2, "time={time}, id={id}");
            assert_eq!(run(root, Some(&zip)).is_ok(), id != 2);
            if id != 2 {
                fs::remove_file(&zip).unwrap();
            } else {
                assert!(!zip.exists());
            }
        }
    }

    #[test]
    fn invalid_manifest_identifies_fields_before_reading_events() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let zip = root.join("report.zip");
        let base = json!({"schema_version":1,"mark_id":993811,"requested_ns":[-1000000000,0],
            "actual_ns":[0,0],"stats_available":false,"statistics_reason":"unsupported",
            "gaps":0,"stop":"complete"});
        for (field, value, hint) in [
            ("mark_id", json!(0), "positive"),
            ("target_object_id", json!(0), "positive"),
            ("gaps", json!(crate::recorder::LIMIT), "mark row"),
            ("gaps", json!(u64::MAX), "mark row"),
            ("requested_ns", json!([0, 0]), "before"),
            ("actual_ns", json!([1, -1]), "starts after it ends"),
            ("actual_ns", json!([1, 1]), "starts after the mark at zero"),
            ("actual_ns", json!([-2, -1]), "ends before the mark at zero"),
            (
                "actual_ns",
                json!([-1000000001, 0]),
                "starts earlier than requested_ns allows",
            ),
            (
                "actual_ns",
                json!([0, 1]),
                "ends later than requested_ns allows",
            ),
            (
                "actual_ns",
                json!([-1000000001, 1]),
                "starts earlier than requested_ns allows",
            ),
            ("stats_available", json!(true), "statistics_reason"),
        ] {
            let mut manifest = base.clone();
            manifest[field] = value;
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            for output in [None, Some(zip.as_path())] {
                let err = run(root, output).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData);
                let message = err.to_string();
                for part in ["manifest.json", field, hint] {
                    assert!(message.contains(part), "{message}");
                }
                assert!(!message.contains("993811"));
            }
            assert!(!zip.exists());
        }
    }

    #[test]
    fn requested_window_must_fit_inspector_limits_even_for_short_captures() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        fs::write(root.join("events.jsonl"), json!(mark).to_string()).unwrap();
        for (start, end, invalid) in [
            (-1_000_000_000_i64, 0_i64, None),
            (-120_000_000_000, 60_000_000_000, None),
            (-999_999_999, 0, Some(0)),
            (-120_000_000_001, 0, Some(0)),
            (-1_000_000_000, 60_000_000_001, Some(1)),
            (-1_000_000_000, -1, Some(1)),
            (i64::MIN, i64::MAX, Some(0)),
        ] {
            let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[start,end],
                "actual_ns":[0,0],"stats_available":false,"gaps":0,"stop":"interrupted"});
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            let out = root.join(format!("{start}-{end}.zip"));
            for output in [None, Some(out.as_path())] {
                let result = run(root, output);
                let Some(index) = invalid else {
                    assert!(result.is_ok(), "{start}..{end}");
                    continue;
                };
                let err = result.unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{start}..{end}");
                let message = err.to_string();
                for part in [format!("requested_ns[{index}]"), "nanosecond".into()] {
                    assert!(message.contains(&part), "{start}..{end}: {message}");
                }
            }
            assert_eq!(out.exists(), invalid.is_none());
        }
    }

    #[test]
    fn history_gaps_do_not_hide_the_hint_for_an_interrupted_tail() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manifest = json!({"schema_version":1,"mark_id":2,"requested_ns":[-30000000000i64,1000000000],
            "actual_ns":[-1,1],"stats_available":false,"gaps":1,"stop":"interrupted"});
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        let earlier = Record::new(-1, Kind::Mark, Op::Dropout, 1);
        let mark = Record {
            seq: 2,
            ..Record::new(0, Kind::Mark, Op::Dropout, 2)
        };
        for (time, seq, show_hint) in [(-1, 1, true), (0, 1, true), (0, 3, false), (1, 3, false)] {
            let gap = Record {
                seq,
                lost: Some(2),
                ..Record::new(time, Kind::Gap, Op::Overflow, 0)
            };
            let mut rows = [earlier, mark, gap];
            rows.sort_by_key(|r| (r.t_ns, r.seq));
            fs::write(
                root.join("events.jsonl"),
                rows.map(|r| json!(r).to_string()).join("\n"),
            )
            .unwrap();
            let report = &files(root).unwrap()["report.md"];
            assert!(report.contains("Check the gap rows"));
            assert_eq!(
                report.contains("Saved mark"),
                show_hint,
                "{time}, {seq}: {report}"
            );
            assert_eq!(report.contains("shorter `--before`"), time < 0);
        }
    }

    #[test]
    fn window_coverage_and_stop_reason_are_independent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let gap = json!(Record::new(0, Kind::Gap, Op::Lost, 0));
        let mut mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        mark.seq = 1;
        let mark = json!(mark);
        for (actual, stop, expected) in [
            (
                [-800_000_000, 100_000_000],
                "complete",
                "Recorded -800 to 100 ms. The window starts 200 ms later than requested.",
            ),
            (
                [-1_000_000_000, 250_000],
                "interrupted",
                "Recorded -1000 to 0.25 ms. The window ends 99.75 ms earlier than requested.",
            ),
            (
                [-999_999_999, 99_999_999],
                "complete",
                "Recorded -999.999999 to 99.999999 ms. The window starts 0.000001 ms later than requested. The window ends 0.000001 ms earlier than requested.",
            ),
            (
                [0, 0],
                "interrupted",
                "Recorded 0 to 0 ms. The window starts 1000 ms later than requested. The window ends 100 ms earlier than requested.",
            ),
            (
                [0, 0],
                "disconnected",
                "Recorded 0 to 0 ms. The window starts 1000 ms later than requested. The window ends 100 ms earlier than requested.",
            ),
            ([-1_000_000_000, 100_000_000], "complete", ""),
            ([-1_000_000_000, 100_000_000], "interrupted", ""),
            ([-1_000_000_000, 100_000_000], "disconnected", ""),
        ] {
            for (gaps, rows) in [(0, format!("{mark}\n")), (1, format!("{gap}\n{mark}\n"))] {
                fs::write(root.join("events.jsonl"), rows).unwrap();
                let manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,100000000],
                    "actual_ns":actual,"stats_available":false,"gaps":gaps,"stop":stop});
                fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
                let files = files(root).unwrap();
                let report = &files["report.md"];
                assert_eq!(
                    report.contains("Monitoring was interrupted."),
                    stop == "interrupted"
                );
                assert_eq!(
                    report.contains("Monitoring was lost."),
                    stop == "disconnected"
                );
                assert_eq!(
                    report.contains("Start a new monitoring session"),
                    stop == "disconnected"
                );
                assert_eq!(report.contains("Gap rows by operation"), gaps == 1);
                assert_eq!(report.contains("Partial window"), !expected.is_empty());
                assert_eq!(
                    report.contains("Start monitoring earlier"),
                    gaps == 0 && actual[0] > -1_000_000_000
                );
                assert_eq!(
                    report.contains("Saved mark"),
                    actual[1] < 100_000_000 && stop == "interrupted"
                );
                let coverage = report
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix("Partial window. Requested -1000 to 100 ms. ")
                    })
                    .unwrap_or_default();
                assert_eq!(coverage, expected);
            }
        }
    }

    #[test]
    fn report_explains_missing_driver_statistics_only_when_the_reason_is_known() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mark = Record::new(0, Kind::Mark, Op::Dropout, 1);
        fs::write(root.join("events.jsonl"), json!(mark).to_string()).unwrap();
        for (available, reason) in [(false, Some("unsupported")), (false, None), (true, None)] {
            let mut manifest = json!({"schema_version":1,"mark_id":1,"requested_ns":[-1000000000,0],
                "actual_ns":[0,0],"stats_available":available,"gaps":0,"stop":"complete"});
            if let Some(reason) = reason {
                manifest["statistics_reason"] = json!(reason);
            }
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            let shared = files(root).unwrap();
            let (_, unknown) = shared["report.md"].split_once("## Unknown").unwrap();
            assert_eq!(
                unknown.contains("Driver statistics were unavailable"),
                !available
            );
            assert_eq!(
                unknown.contains("did not support collecting them"),
                reason.is_some()
            );
        }
    }

    #[test]
    fn local_identifiers_and_private_metadata_do_not_change_archive_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let export = |local: u64, state: State| {
            let root = dir.path().join(format!("private-{local}"));
            fs::create_dir_all(&root).unwrap();
            let manifest = json!({
                "schema_version": 1, "mark_id": local, "target_object_id": local + 1,
                "requested_ns": [-1000000000, 0], "actual_ns": [-1, 0],
                "stats_available": false, "gaps": 0, "stop": "complete",
                "name": format!("private user {local}"), "path": root.to_string_lossy(),
                "token": format!("token-{local}")
            });
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            let mut node = Record::new(-1, Kind::Node, Op::Snapshot, local + 1);
            node.state = Some(state);
            let mut link = Record::new(-1, Kind::Link, Op::Snapshot, local + 2);
            link.from = Some(local + 3);
            link.to = Some(node.object_id);
            let mark = Record::new(0, Kind::Mark, Op::Dropout, local);
            let mut events = String::new();
            for (index, mut row) in [node, link, mark].into_iter().enumerate() {
                row.seq = local + index as u64;
                writeln!(events, "{}", json!(row)).unwrap();
            }
            fs::write(root.join("events.jsonl"), events).unwrap();
            let out = root.join(format!("report-{local}.zip"));
            run(&root, Some(&out)).unwrap();
            let bytes = fs::read(&out).unwrap();
            fs::remove_file(out).unwrap();
            bytes
        };

        let original = export(1, State::Active);
        assert!(
            original == export(987654, State::Active),
            "local details changed the shared ZIP"
        );
        assert!(
            original != export(1, State::Idle),
            "the shared ZIP lost the node state change"
        );
    }

    #[test]
    fn preview_matches_zip_and_only_exports_whitelisted_data() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("manifest.json");
        let mut m = json!({"schema_version":1,"mark_id":993811,"requested_ns":[-1000000000,0],
            "actual_ns":[-800000000,0],"stats_available":false,"gaps":0,"stop":"complete",
            "statistics_reason":"unsupported",
            "name":"Jane Doe","path":"/home/Jane","subtitle":"SECRET","token":"TOKEN",
            "argv":["--PRIVATE-ARG"],"log":"PRIVATE-LOG"});
        fs::write(&path, m.to_string()).unwrap();
        fs::write(root.join("extra.txt"), "SECRET").unwrap();
        let mut rows = String::new();
        for (i, (t, kind, op)) in [
            (-800000000, Kind::Link, Op::Remove),
            (0, Kind::Link, Op::Add),
            (0, Kind::Mark, Op::Dropout),
        ]
        .into_iter()
        .enumerate()
        {
            let mut r = Record::new(t, kind, op, 993811 + i as u64 - 2);
            r.seq = i as u64;
            if kind == Kind::Link {
                r.from = Some(987654);
                r.to = Some(987655);
            }
            rows.push_str(&format!("{}\n", json!(r)));
        }
        fs::write(root.join("events.jsonl"), &rows).unwrap();
        let preview = run(root, None).unwrap();
        let shared: Value =
            serde_json::from_str(preview["files"]["manifest.json"].as_str().unwrap()).unwrap();
        assert_eq!(shared["statistics_reason"], "unsupported");
        let missing = root.join("PRIVATE-DIR");
        let error = run(root, Some(&missing.join("report.zip"))).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        let message = error.to_string();
        assert!(!message.contains("PRIVATE-DIR"), "{message}");
        assert!(
            message.contains("ZIP output directory not found. Create it first"),
            "{message}"
        );
        assert!(message.contains("--out") && message.contains("existing directory"));
        assert!(!missing.exists());

        #[cfg(target_os = "linux")]
        {
            let output_dir = root.join("PRIVATE-OUTPUT");
            fs::create_dir(&output_dir).unwrap();
            let dangling = root.join("PRIVATE-link.zip");
            std::os::unix::fs::symlink(&missing, &dangling).unwrap();
            for path in [&output_dir, &dangling] {
                let err = run(root, Some(path)).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
                assert!(err.to_string().contains("--out"));
                assert!(!err.to_string().contains("PRIVATE"));
            }
            assert_eq!(fs::read_link(&dangling).unwrap(), missing);
            assert!(!missing.exists());
            let long_name = output_dir.join("PRIVATE".repeat(40));
            let message = run(root, Some(&long_name)).unwrap_err().to_string();
            assert!(
                message.contains("ZIP") && message.contains("--out"),
                "{message}"
            );
            assert!(!message.contains("PRIVATE"), "{message}");
            assert!(fs::read_dir(output_dir).unwrap().next().is_none());
        }

        let out = root.join("report.zip");
        fs::write(&out, b"existing report").unwrap();
        let error = run(root, Some(&out)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&out).unwrap(), b"existing report");
        assert!(error.to_string().contains("--out"));
        let out = root.join("new-report.zip");
        run(root, Some(&out)).unwrap();
        let mut zip = zip::ZipArchive::new(fs::File::open(&out).unwrap()).unwrap();
        assert_eq!(zip.len(), 3);
        assert!(zip.comment().is_empty());
        let fixed_time = zip::DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0).unwrap();
        for name in ["manifest.json", "report.md", "timeline.csv"] {
            let mut file = zip.by_name(name).unwrap();
            assert_eq!(file.last_modified(), Some(fixed_time));
            assert!(file.comment().is_empty());
            assert!(file.extra_data().is_none_or(|data| data.is_empty()));
            let mut body = String::new();
            file.read_to_string(&mut body).unwrap();
            assert_eq!(preview["files"][name], body);
            for secret in [
                "Jane",
                "/home",
                "SECRET",
                "TOKEN",
                "PRIVATE-ARG",
                "PRIVATE-LOG",
                "993811",
                "987654",
            ] {
                assert!(!body.contains(secret));
            }
            if name == "timeline.csv" {
                assert!(body.contains("-800.000000,link,A1,A2,A3,remove"));
                assert!(body.contains("0.000000,link,A4,A2,A3,add"));
            }
        }
        fs::write(
            root.join("events.jsonl"),
            rows.replace("\"add\"", "\"SECRET\""),
        )
        .unwrap();
        let error = run(root, None).unwrap_err().to_string();
        assert!(error.contains("events.jsonl at line 2"), "{error}");
        assert!(!error.contains("SECRET"));
        let failed_zip = root.join("failed.zip");
        let invalid = "Invalid UTF-8 in events.jsonl at line 2, byte 7";
        for (tail, expected) in [
            (&b"SECRET\xff"[..], invalid),
            (&b"SECRET\xe3\x81\n"[..], invalid),
            (
                &b"SECRET\xe3\x81"[..],
                "Incomplete UTF-8 in events.jsonl at line 2, byte 7. \
                 Check that the capture was fully saved or copied.",
            ),
        ] {
            let mut corrupt = rows.lines().next().unwrap().as_bytes().to_vec();
            corrupt.extend_from_slice(b"\r\n");
            corrupt.extend_from_slice(tail);
            fs::write(root.join("events.jsonl"), corrupt).unwrap();
            for dest in [None, Some(failed_zip.as_path())] {
                let error = run(root, dest).unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                assert_eq!(error.to_string(), expected);
            }
            assert!(!failed_zip.exists());
        }
        fs::write(root.join("events.jsonl"), rows).unwrap();
        m["statistics_reason"] = json!("SECRET");
        fs::write(&path, m.to_string()).unwrap();
        let error = run(root, None).unwrap_err().to_string();
        assert!(error.contains("manifest.json at line 1"), "{error}");
        assert!(!error.contains("SECRET"));
        m["statistics_reason"] = json!("unsupported");
        m["stats_available"] = json!(true);
        fs::write(&path, m.to_string()).unwrap();
        assert!(run(root, None).is_err());
        m["stats_available"] = json!(false);
        m.as_object_mut().unwrap().remove("statistics_reason");
        fs::write(&path, m.to_string()).unwrap();
        let legacy: Value = serde_json::from_str(&files(root).unwrap()["manifest.json"]).unwrap();
        assert!(legacy.get("statistics_reason").is_none());

        for bad in [json!(2), json!("1")] {
            m["schema_version"] = bad;
            fs::write(&path, m.to_string()).unwrap();
            assert!(run(root, None).is_err());
        }
    }
}
