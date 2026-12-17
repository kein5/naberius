use clap::{Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Clone, ValueEnum)]
pub(crate) enum Axis {
    Version,
    Settings,
    None,
}

fn parse_identifier(value: &str) -> Result<String, &'static str> {
    if value.trim().is_empty() {
        return Err("provide at least one non-whitespace character");
    }
    Ok(value.to_owned())
}

#[derive(Subcommand)]
pub(crate) enum Bench {
    /// Check the scenario, audio files and target ports (currently unavailable)
    #[command(hide = true)]
    Preflight {
        /// Path to the scenario YAML file
        scenario: PathBuf,
        /// Application name, node name or serial number (e.g. serial:49)
        #[arg(long, value_parser = crate::parse_target)]
        target: String,
    },
    /// Measure timing on a simulated audio path (currently unavailable)
    #[command(hide = true)]
    Calibrate {
        /// New directory for results
        #[arg(long)]
        out: PathBuf,
    },
    /// Run a caption benchmark (currently unavailable)
    #[command(hide = true)]
    Run {
        /// Path to the scenario YAML file
        scenario: PathBuf,
        /// Application name, node name or serial number (e.g. serial:49)
        #[arg(long, value_parser = crate::parse_target)]
        target: String,
        /// Version of the application under test
        #[arg(long, value_parser = parse_identifier)]
        version: String,
        /// Name of the caption model under test
        #[arg(long, value_parser = parse_identifier)]
        model: String,
        /// Identifier for the application settings used in this run
        #[arg(long, value_parser = parse_identifier)]
        settings_id: String,
        /// New directory for results
        #[arg(long)]
        out: PathBuf,
    },
    /// Compare two benchmark runs (currently unavailable)
    #[command(hide = true)]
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
