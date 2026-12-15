mod args;
mod config;
mod connector;
mod errors;
mod files;
mod output;
mod prompt;
mod run;
mod state;
mod store;
#[cfg(feature = "x402")]
mod x402;

use args::{Cli, Cmd};
use clap::Parser;
use errors::Error;
use output::Output;
use state::StateCmd;

#[tokio::main]
async fn main() -> std::process::ExitCode {
    // stdout is the command's output: logs go to stderr.
    konduit_telemetry::init("warn");
    let cli = Cli::parse();
    let fmt = cli.fmt;
    let done = match command(cli).await {
        Ok(out) => output::render(fmt, &out).map_err(Error::output),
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

/// One command: config, then (unless it needs no state) the state locked and loaded, the
/// command run, and the state saved, whatever came of it.
async fn command(cli: Cli) -> Result<Output, Error> {
    let config = config::Config::load(&cli.config)?;
    let paths = config.state.clone();
    let (run, parts) = run::Run::new(cli.yes, config);
    let confirm = prompt::Prompt { yes: cli.yes };
    match &cli.cmd {
        Cmd::Info => return Output::of(run.info(&parts)).map_err(Error::output),
        Cmd::State {
            cmd: StateCmd::Dump { which, to },
        } => {
            return Ok(Output::Raw(
                state::dump_to(&paths, *which, *to).map_err(Error::state)?,
            ));
        }
        _ => {}
    }
    let (files, state, save) = files::Files::open(&paths).map_err(Error::state)?;
    let mut ctx = run::Ctx {
        config: parts,
        state,
        io: konduit_client::io::Io::new(|url| run::client_json(url.to_string()), save, confirm),
    };
    let out = run.cmd(&mut ctx, &cli.cmd).await;
    files.save(&ctx.state, out)
}
