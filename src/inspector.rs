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
        .ok_or_else(|| format!("expected {min}s..{max}s"))
}

pub(crate) fn parse_session(value: &str) -> Result<u32, &'static str> {
    value
        .parse::<u32>()
        .ok()
        .filter(|&id| id != 0 && value == id.to_string())
        .ok_or("expected the numeric session ID printed by diagnose")
}

#[derive(Subcommand)]
pub(crate) enum Inspector {
    /// List PipeWire nodes, links and the default input on Linux
    Doctor {
        /// Filter by application name, node name or serial number (e.g. serial:49)
        #[arg(long, value_parser = crate::parse_target)]
        target: Option<String>,
    },
    /// Monitor an audio path on Linux until you press Ctrl+C
    Diagnose {
        /// Select one application or node by name or use a serial from doctor (e.g. serial:49)
        #[arg(long, value_parser = crate::parse_target)]
        target: String,
        /// Keep this much history before each mark (1s to 120s)
        #[arg(long,default_value="30s",value_parser=|s:&str|seconds(s,MIN_BEFORE,MAX_BEFORE))]
        before: u8,
        /// Continue recording after each mark for this long (0s to 60s)
        #[arg(long,default_value="10s",value_parser=|s:&str|seconds(s,0,MAX_AFTER))]
        after: u8,
        /// Create a new directory with one subdirectory per saved mark
        #[arg(long)]
        out: PathBuf,
    },
    /// Mark a dropout in a running Linux monitoring session
    Mark {
        /// Identify the event you noticed
        #[arg(long, value_enum)]
        event: Event,
        /// Use the ID printed by diagnose when multiple sessions are running
        #[arg(long, value_parser = parse_session)]
        session: Option<u32>,
    },
    /// Preview or export a redacted report for one saved mark
    Report {
        /// Directory for a single mark (e.g. ./cuts/1)
        dir: PathBuf,
        /// Show the redacted files and excluded categories without writing a ZIP
        #[arg(long,required_unless_present="redact",conflicts_with_all=["redact","out"])]
        preview: bool,
        /// Write the redacted files to a ZIP using --out
        #[arg(long, requires = "out")]
        redact: bool,
        /// Choose a new ZIP file path (e.g. diagnostic.zip)
        #[arg(long, requires = "redact")]
        out: Option<PathBuf>,
    },
}
impl Inspector {
    pub fn run(self) -> crate::Outcome {
        match self {
            Self::Report { dir, out, .. } => {
                crate::report::run(&dir, out.as_deref()).map_err(|e| (1, e.to_string()))
            }
            #[cfg(target_os = "linux")]
            Self::Doctor { target } => crate::monitor::doctor(target.as_deref()),
            #[cfg(target_os = "linux")]
            Self::Diagnose {
                target,
                before,
                after,
                out,
            } => crate::monitor::diagnose(target, before, after, out),
            #[cfg(target_os = "linux")]
            Self::Mark { session, .. } => crate::monitor::mark(session.map(|id| id.to_string())),
            #[cfg(not(target_os = "linux"))]
            _ => crate::unavailable(),
        }
    }
}
