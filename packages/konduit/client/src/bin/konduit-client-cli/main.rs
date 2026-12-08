mod cli;
mod config;
mod connector;
mod edit;
mod output;
mod prompt;
mod select;
mod state;
mod status;
mod store;

use clap::Parser;
use cli::Cli;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // stdout is the command's output: logs go to stderr.
    konduit_telemetry::init("warn");
    let cli = Cli::parse();
    let fmt = cli.fmt;
    let out = cli.run().await?;
    output::render(fmt, &out)
}
