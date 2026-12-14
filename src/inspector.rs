use clap::{Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Clone, ValueEnum)]
pub(crate) enum Event {
    Dropout,
}

fn seconds(value: &str, min: u8, max: u8) -> Result<u8, String> {
    value
        .strip_suffix('s')
        .and_then(|s| s.parse().ok())
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| format!("expected {min}s..{max}s"))
}

#[derive(Subcommand)]
pub(crate) enum Inspector {
    Doctor {
        #[arg(long, value_parser = crate::parse_target)]
        target: Option<String>,
    },
    Diagnose {
        #[arg(long, value_parser = crate::parse_target)]
        target: String,
        #[arg(long,default_value="30s",value_parser=|s:&str|seconds(s,1,120))]
        before: u8,
        #[arg(long,default_value="10s",value_parser=|s:&str|seconds(s,0,60))]
        after: u8,
        #[arg(long)]
        out: PathBuf,
    },
    Mark {
        #[arg(long, value_enum)]
        event: Event,
        #[arg(long)]
        session: Option<String>,
    },
    Report {
        dir: PathBuf,
        #[arg(long,required_unless_present="redact",conflicts_with_all=["redact","out"])]
        preview: bool,
        #[arg(long, requires = "out")]
        redact: bool,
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
            Self::Mark { session, .. } => crate::monitor::mark(session),
            #[cfg(not(target_os = "linux"))]
            _ => crate::unavailable(),
        }
    }
}
