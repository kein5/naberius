use clap::{Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Clone, ValueEnum)]
pub(crate) enum Axis {
    Version,
    Settings,
    None,
}

#[derive(Subcommand)]
pub(crate) enum Bench {
    Preflight {
        scenario: PathBuf,
        #[arg(long, value_parser = crate::parse_target)]
        target: String,
    },
    Calibrate {
        #[arg(long)]
        out: PathBuf,
    },
    Run {
        scenario: PathBuf,
        #[arg(long, value_parser = crate::parse_target)]
        target: String,
        #[arg(long)]
        version: String,
        #[arg(long)]
        model: String,
        #[arg(long)]
        settings_id: String,
        #[arg(long)]
        out: PathBuf,
    },
    Compare {
        base: PathBuf,
        current: PathBuf,
        #[arg(long, value_enum, default_value = "version")]
        vary: Axis,
    },
}
impl Bench {
    pub fn run(self) -> crate::Outcome {
        crate::unavailable()
    }
}
