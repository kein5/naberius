#[cfg(target_os = "linux")]
mod calibration;
#[cfg(target_os = "linux")]
mod preflight;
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
    #[cfg(not(target_os = "linux"))]
    pub fn run(self) -> crate::Outcome {
        crate::unavailable()
    }

    #[cfg(target_os = "linux")]
    pub fn run(self) -> crate::Outcome {
        match self {
            Self::Preflight { scenario, target } => preflight::run(&scenario, &target),
            Self::Calibrate { out } => calibration::run(&out),
            _ => crate::unavailable(),
        }
    }
}
