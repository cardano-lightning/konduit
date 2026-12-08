mod args;
mod config;
mod connector;
mod edit;
mod errors;
mod kept;
mod output;
mod policy;
mod prompt;
mod resolve;
mod run;
mod state;
mod status;
mod store;

use clap::Parser;

#[tokio::main]
async fn main() -> std::process::ExitCode {
    // stdout is the command's output: logs go to stderr.
    konduit_telemetry::init("warn");
    let cli = args::Cli::parse();
    let fmt = cli.fmt;
    let done = match cli.run().await {
        Ok(out) => output::render(fmt, &out).map_err(errors::Error::from),
        Err(e) => Err(e),
    };
    match done {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
