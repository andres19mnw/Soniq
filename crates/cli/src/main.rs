//! Punto de entrada del binario `soniq-cli`.

use clap::Parser;
use std::process::ExitCode;

use soniq_cli::{run, Cli};

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Err(error) = run(cli) {
        eprintln!("error: {error}");
        return ExitCode::from(1);
    }
    ExitCode::from(0)
}
