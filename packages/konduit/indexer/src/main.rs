use clap::Parser;
mod cmd;

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum OutputFormat {
    Text,
    Yaml,
    Json,
}

#[derive(Debug, clap::Parser)]
#[clap(
    version = konduit_build_info::version!(),
    disable_version_flag = true,
    arg = konduit_build_info::version_arg(),
    about = "Konduit channel-state indexer: walks Kupo matches into the local SQLite DB.",
    long_about = None
)]
struct Cli {
    #[command(flatten)]
    config: konduit_config::Args,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, clap::Subcommand)]
enum Cmd {
    /// Run a sync pass against Kupo and persist indexed state to the SQLite store.
    Index,
    Show(cmd::show::Args),
}

#[cfg(feature = "cli")]
fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let sources = cli.config.sources(
        std::path::Path::new(cmd::config::DEFAULT_FILE),
        cmd::config::ENV_PREFIX,
    );
    let config = anyhow::Context::with_context(sources.load(), || {
        format!(
            "config from {:?}, then env {}*",
            sources.files, sources.env_prefix
        )
    })?;
    match cli.cmd {
        Cmd::Index => cmd::index::run(config),
        Cmd::Show(args) => cmd::show::run(config, args),
    }
}
