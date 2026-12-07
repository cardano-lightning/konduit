mod cli;
mod connector;
mod output;
mod prompt;
mod store;

use clap::Parser;
use cli::Cli;

/// Load env if exists
fn load_env(path: &str) -> anyhow::Result<()> {
    if std::fs::exists(path)? {
        dotenvy::from_filename(path)
            .map_err(|err| anyhow::anyhow!("{err}").context("failed to load env"))?;
    }
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    load_env(".env.consumer")?;
    load_env(".env")?;
    env_logger::init();
    let cli = Cli::parse();
    let out = cli.run().await?;
    output::render(cli.fmt, &out)
}
