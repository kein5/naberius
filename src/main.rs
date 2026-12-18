mod bench;
#[cfg(target_os = "linux")]
mod graph;
mod inspector;
#[cfg(target_os = "linux")]
mod monitor;
pub mod recorder;
mod report;

use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    process::ExitCode,
};

#[derive(Parser)]
#[command(
    version,
    about = "Trace PipeWire audio dropouts on Linux and export redacted reports"
)]
struct Cli {
    /// Print a single versioned JSON object to stdout
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

fn is_target_name(value: &str) -> bool {
    !value.trim().is_empty() && !value.starts_with("serial:") && !value.contains('\0')
}

fn parse_target(value: &str) -> Result<String, &'static str> {
    let is_serial = value
        .strip_prefix("serial:")
        .is_some_and(|n| n.parse::<u64>().is_ok());
    if !is_serial && !is_target_name(value) {
        return Err(
            "expected an application name, node name, or serial:NUMBER (for example, serial:49)",
        );
    }
    Ok(value.to_owned())
}

#[derive(Subcommand)]
enum Command {
    #[command(flatten)]
    Inspector(inspector::Inspector),
    /// Explore planned benchmark commands (currently unavailable)
    #[command(subcommand, hide = true)]
    Bench(bench::Bench),
}

// A closed progress pipe must not interrupt saving marks or returning JSON.
fn diagnostic(message: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{message}");
}

type Outcome = Result<Value, (u8, String)>;
fn unavailable() -> Outcome {
    Err((4, "This operation is not available in this build".into()))
}

fn main() -> ExitCode {
    run().unwrap_or_else(|err| {
        let _ = writeln!(io::stderr(), "Could not write to stdout ({err}).");
        ExitCode::FAILURE
    })
}

fn run() -> io::Result<ExitCode> {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) if !err.use_stderr() => {
            // clap's exit() ignores write errors for help and version output.
            err.print()?;
            return Ok(ExitCode::SUCCESS);
        }
        Err(err) => {
            // Parsing failed before clap could return the global flag.
            if std::env::args_os()
                .skip(1)
                .take_while(|arg| arg != "--")
                .any(|arg| arg == "--json")
            {
                writeln!(
                    io::stdout(),
                    "{}",
                    json!({"schema_version":1,"error":"Invalid arguments"})
                )
                .inspect_err(|_| {
                    // A failed JSON write returns before clap can print the usage error.
                    let _ = err.print();
                })?;
            }
            err.exit()
        }
    };
    let mut details = inspector::Details::default();
    let result = match cli.command {
        Command::Inspector(cmd) => cmd.run(&mut details),
        Command::Bench(cmd) => cmd.run(),
    };
    // Move potentially large previews into the response without reserializing them.
    let mut payload = json!({"schema_version":1});
    let code = match result {
        Ok(result) => {
            payload["result"] = result;
            0
        }
        Err((code, error)) => {
            diagnostic(format_args!("{error}"));
            payload["error"] = Value::String(error);
            code
        }
    };
    if cli.json {
        if let Some(selection) = details.target_selection {
            payload["target_selection"] = selection;
        }
        if let Some(ids) = details.available_session_ids {
            payload["available_session_ids"] = Value::from_iter(ids);
        }
        if let Some(ids) = details.saved_mark_ids {
            payload["saved_mark_ids"] = Value::from_iter(ids);
        }
    }
    write_output(&payload, cli.json).inspect_err(|_| {
        if let Some(id) = payload["result"]["mark_id"].as_u64() {
            diagnostic(format_args!(
                "Accepted mark {id}. Wait for 'Saved mark {id}' in naberius diagnose. Do not repeat this mark."
            ));
        } else if payload["result"]["entries"].is_array() {
            diagnostic(format_args!(
                "Saved redacted ZIP. Check the file specified by --out before retrying."
            ));
        }
    })?;
    Ok(code.into())
}

fn write_output(payload: &Value, json: bool) -> io::Result<()> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    if json {
        writeln!(out, "{payload}")?;
    } else if let Some(entries) = payload["result"]["entries"].as_array() {
        writeln!(
            out,
            "Saved redacted ZIP with {} files (uncompressed sizes).",
            entries.len()
        )?;
        for entry in entries {
            writeln!(
                out,
                "{} ({} bytes)",
                entry["name"].as_str().unwrap(),
                entry["bytes"]
            )?;
        }
    } else if let Some(result) = payload.get("result") {
        if let (Some(id), Some(start), Some(end)) = (
            result["mark_id"].as_u64(),
            result["requested_ns"][0].as_i64(),
            result["requested_ns"][1].as_i64(),
        ) {
            writeln!(
                out,
                "Accepted mark {id}. Requested {}s before and {}s after the mark.\nWait for 'Saved mark {id}' in naberius diagnose before pressing Ctrl+C.",
                start.unsigned_abs() as f64 / 1e9,
                end as f64 / 1e9
            )?;
        } else if let Some(files) = result["files"].as_object() {
            writeln!(
                out,
                "Redacted preview of {} files (uncompressed sizes).",
                files.len()
            )?;
            for (name, body) in files {
                writeln!(out, "{name} ({} bytes)", body.as_str().unwrap().len())?;
            }
            let excluded = result["excluded"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            writeln!(out, "Excluded {excluded}.\n")?;
            for (name, body) in files {
                writeln!(out, "--- {name} ---\n{}", body.as_str().unwrap())?;
            }
        } else {
            writeln!(out, "{result:#}")?;
        }
    }
    out.flush()
}
