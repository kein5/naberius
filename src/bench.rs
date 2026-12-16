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
    /// Check the scenario, audio files and target ports (currently unavailable)
    Preflight {
        /// Path to the scenario YAML file
        scenario: PathBuf,
        /// Application name, node name or serial number (e.g. serial:49)
        #[arg(long, value_parser = crate::parse_target)]
        target: String,
    },
    /// Measure timing on a simulated audio path (currently unavailable)
    Calibrate {
        /// New directory for results
        #[arg(long)]
        out: PathBuf,
    },
    /// Run a caption benchmark (currently unavailable)
    Run {
        /// Path to the scenario YAML file
        scenario: PathBuf,
        /// Application name, node name or serial number (e.g. serial:49)
        #[arg(long, value_parser = crate::parse_target)]
        target: String,
        /// Version of the application under test
        #[arg(long)]
        version: String,
        /// Name of the caption model under test
        #[arg(long)]
        model: String,
        /// Identifier for the application settings used in this run
        #[arg(long)]
        settings_id: String,
        /// New directory for results
        #[arg(long)]
        out: PathBuf,
    },
    /// Compare two benchmark runs (currently unavailable)
    Compare {
        /// Baseline run directory
        base: PathBuf,
        /// Run directory to compare against the baseline
        current: PathBuf,
        /// Which factor may differ between runs (none for a repeat)
        #[arg(long, value_enum, default_value = "version")]
        vary: Axis,
    },
}
impl Bench {
    pub fn run(self) -> crate::Outcome {
        crate::unavailable()
    }
}
