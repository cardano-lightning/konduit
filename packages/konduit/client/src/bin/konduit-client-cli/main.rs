mod cli;
mod config;
mod connector;
mod edit;
mod errors;
mod output;
mod prompt;
mod select;
mod state;
mod status;
mod store;

use clap::Parser;
use cli::Cli;

#[tokio::main]
async fn main() -> std::process::ExitCode {
    // stdout is the command's output: logs go to stderr.
    konduit_telemetry::init("warn");
    let cli = Cli::parse();
    let fmt = cli.fmt;
    let done = match cli.run().await {
        Ok(out) => output::render(fmt, &out),
        Err(e) => Err(e),
    };
    match done {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            // One line: the cause chain joined, and a hint where there is one.
            eprintln!("error: {}", errors::line(&e));
            std::process::ExitCode::FAILURE
        }
    }
}
