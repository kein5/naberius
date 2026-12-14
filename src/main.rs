mod bench;
mod inspector;
pub mod recorder;
mod report;

use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::process::ExitCode;

#[derive(Parser)]
#[command(version, about = "Inspect audio paths and benchmark caption delivery")]
struct Cli {
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(flatten)]
    Inspector(inspector::Inspector),
    #[command(subcommand)]
    Bench(bench::Bench),
}

type Outcome = Result<Value, (u8, String)>;
fn unavailable() -> Outcome {
    Err((4, "This operation is not available in this build".into()))
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Inspector(cmd) => cmd.run(),
        Command::Bench(cmd) => cmd.run(),
    };
    let (code, payload) = match result {
        Ok(result) => (0, json!({"schema_version":1,"result":result})),
        Err((code, error)) => {
            eprintln!("{error}");
            (code, json!({"schema_version":1,"error":error}))
        }
    };
    if cli.json {
        println!("{payload}");
    } else if code == 0 {
        if let Some(files) = payload["result"]["files"].as_object() {
            for (name, body) in files {
                println!("--- {name} ---\n{}", body.as_str().unwrap());
            }
            println!("Excluded {}", payload["result"]["excluded"]);
        } else {
            println!("{:#}", payload["result"]);
        }
    }
    code.into()
}
