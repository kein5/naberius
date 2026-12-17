use clap::{Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Clone, ValueEnum)]
pub(crate) enum Event {
    Dropout,
}

pub(crate) const MIN_BEFORE: u8 = 1;
pub(crate) const MAX_BEFORE: u8 = 120;
pub(crate) const MAX_AFTER: u8 = 60;

pub(crate) fn valid_requested_window([start, end]: [i64; 2]) -> bool {
    let ns = |seconds: u8| i64::from(seconds) * 1_000_000_000;
    (-ns(MAX_BEFORE)..=-ns(MIN_BEFORE)).contains(&start) && (0..=ns(MAX_AFTER)).contains(&end)
}

fn seconds(value: &str, min: u8, max: u8) -> Result<u8, String> {
    value
        .strip_suffix('s')
        .and_then(|s| s.parse().ok())
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| {
            format!("use whole seconds from {min}s to {max}s with the s suffix (e.g. 10s)")
        })
}

pub(crate) fn parse_session(value: &str) -> Result<u32, &'static str> {
    const INVALID: &str =
        "use the session ID printed by diagnose (1 to 4294967295, without a sign or leading zeros)";
    // u32 parsing alone also accepts leading zeros and a plus sign.
    if !matches!(value.as_bytes().first(), Some(b'1'..=b'9')) {
        return Err(INVALID);
    }
    value.parse().map_err(|_| INVALID)
}

#[derive(Subcommand)]
pub(crate) enum Inspector {
    /// List PipeWire nodes, links and the default input on Linux
    #[command(
        after_help = "Run without --target to list visible nodes. With --target, use an exact\napplication name, node name or serial such as serial:49. If no nodes or\nmultiple nodes match, doctor exits with status 4. With --json, check\ntarget_selection.nodes for matches and target_selection.hint for advice."
    )]
    Doctor {
        /// Filter by application name, node name or serial number (e.g. serial:49)
        #[arg(long, value_parser = crate::parse_target)]
        target: Option<String>,
    },
    /// Monitor an audio path on Linux until you press Ctrl+C
    #[command(
        after_help = "Wait for 'Ready, session'. When you notice a dropout, run the printed
mark command in another terminal. Wait for 'Saved mark' for each dropout
before pressing Ctrl+C. Stopping without a mark discards the history."
    )]
    Diagnose {
        /// Select one application or node by name or use a serial from doctor (e.g. serial:49)
        #[arg(long, value_parser = crate::parse_target)]
        target: String,
        /// Keep this much history before each mark (1s to 120s)
        #[arg(long,default_value="30s",value_parser=|s:&str|seconds(s,MIN_BEFORE,MAX_BEFORE))]
        before: u8,
        /// Time to save after each mark (0s to 60s). With 0s, the saved window ends at the mark and monitoring continues
        #[arg(long,default_value="10s",value_parser=|s:&str|seconds(s,0,MAX_AFTER))]
        after: u8,
        /// Create a new directory under an existing writable parent, with one subdirectory per saved mark
        #[arg(long)]
        out: PathBuf,
    },
    /// Mark a dropout in a running Linux monitoring session
    #[command(after_help = "\
With one running session, omitting --session sends a mark even with --json.
With several sessions, omitting --session sends no mark. With --json, the
error lists the IDs in available_session_ids. To select a session, pass
--session the ID printed after 'Ready, session' by naberius diagnose.")]
    Mark {
        /// Identify the event you noticed
        #[arg(long, value_enum)]
        event: Event,
        /// Use the ID printed by diagnose when multiple sessions are running
        #[arg(long, value_parser = parse_session)]
        session: Option<u32>,
    },
    /// Preview or export a redacted report for one saved mark
    #[command(
        after_help = "Examples:\n  naberius report ./cuts/1 --preview\n  naberius report ./cuts/1 --redact --out diagnostic.zip"
    )]
    Report {
        /// Directory for a single saved mark (e.g. ./cuts/1) containing manifest.json and events.jsonl
        dir: PathBuf,
        /// Show the redacted files and excluded categories without writing a ZIP
        #[arg(
            long,
            required_unless_present_any = ["redact", "out"],
            conflicts_with_all = ["redact", "out"]
        )]
        preview: bool,
        /// Write the redacted files to a ZIP using --out
        #[arg(long, requires = "out")]
        redact: bool,
        /// Choose a new ZIP path in an existing directory (e.g. diagnostic.zip). Existing files are never overwritten
        #[arg(long, requires = "redact")]
        out: Option<PathBuf>,
    },
}

#[derive(Default)]
pub(crate) struct Details {
    pub available_session_ids: Option<Vec<u32>>,
    pub saved_mark_ids: Option<Vec<u64>>,
    pub target_selection: Option<serde_json::Value>,
}

impl Inspector {
    pub fn run(self, details: &mut Details) -> crate::Outcome {
        match self {
            Self::Report { dir, out, .. } => {
                crate::report::run(&dir, out.as_deref()).map_err(|e| (1, e.to_string()))
            }
            #[cfg(target_os = "linux")]
            Self::Doctor { target } => crate::monitor::doctor(target.as_deref(), details),
            #[cfg(target_os = "linux")]
            Self::Diagnose {
                target,
                before,
                after,
                out,
            } => crate::monitor::diagnose(target, before, after, out, details),
            #[cfg(target_os = "linux")]
            Self::Mark { session, .. } => crate::monitor::mark(session, details),
            #[cfg(not(target_os = "linux"))]
            _ => {
                let _ = details;
                crate::unavailable()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_session;

    #[test]
    fn session_ids_must_match_the_decimal_socket_name() {
        assert_eq!(parse_session("1"), Ok(1));
        assert_eq!(parse_session("4294967295"), Ok(u32::MAX));
        for value in ["", "0", "01", "+1", "-1", " 1", "1 ", "1a", "4294967296"] {
            assert!(parse_session(value).is_err(), "{value:?}");
        }
    }
}
