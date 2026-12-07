mod cli;
mod config;
mod connector;
mod output;
mod prompt;
mod store;

use clap::Parser;
use cli::Cli;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    env_logger::init();
    let cli = Cli::parse();
    let fmt = cli.fmt;
    let out = cli.load()?.run().await?;
    output::render(fmt, &out)
}
