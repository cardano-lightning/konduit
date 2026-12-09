use clap::{Parser, Subcommand};
use konduit_server::{Config, admin, cln, config, index, server};
use std::sync::Arc;
use tokio::{sync::RwLock, time::interval};
use tracing::Instrument;

#[derive(Parser, Debug)]
#[command(
    name = "konduit-server",
    about = "Konduit adaptor: serves consumers, claims on chain",
    version = konduit_build_info::version!(),
    disable_version_flag = true,
    arg = konduit_build_info::version_arg(),
)]
struct Cli {
    #[command(flatten)]
    config: konduit_config::Args,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run the server
    Serve,
}

#[actix_web::main]
async fn main() -> anyhow::Result<()> {
    // Counted whatever `RUST_LOG` says: every event of ours, down to debug.
    let metrics = Arc::new(
        konduit_telemetry::metrics::Metrics::new("konduit_server")
            .with_info("build_info", &[("version", konduit_build_info::version!())]),
    );
    konduit_telemetry::init_with_metrics(
        "konduit_server=info,konduit_claim=info,cln_rail=info,warn",
        "konduit_server=debug,konduit_claim=debug,cln_rail=debug,bln_rail=debug,off",
        Arc::clone(&metrics),
    );
    let cli = Cli::parse();
    let sources = cli.config.sources(
        std::path::Path::new(config::DEFAULT_FILE),
        config::ENV_PREFIX,
    );
    let config: Config = anyhow::Context::with_context(sources.load(), || {
        format!(
            "config from {:?}, then env {}*",
            sources.files, sources.env_prefix
        )
    })?;
    match cli.command {
        Command::Serve => serve(config, metrics).await,
    }
}

async fn serve(
    config: Config,
    metrics: Arc<konduit_telemetry::metrics::Metrics>,
) -> anyhow::Result<()> {
    tracing::info!(version = konduit_build_info::version!(), "server.started");
    // Bound before anything else starts, so a bad address fails at once.
    let metrics_server = config
        .telemetry
        .listen
        .as_deref()
        .map(|addr| server::metrics::serve(addr, metrics))
        .transpose()?;
    let claimer_config = config.claimer();
    let mut info = config.info();

    // FX
    let fx_every = config.fx.every;
    let fx_client = config.fx.source.build()?;
    let fx_init_state = fx_client.get().await?;
    let fx_state = Arc::new(RwLock::new(fx_init_state));
    let fx_state_clone = fx_state.clone();

    if !fx_every.is_zero() {
        tokio::spawn(async move {
            let mut ticker = interval(fx_every);
            loop {
                ticker.tick().await;
                async {
                    match fx_client.get().await {
                        Ok(new_state) => {
                            let mut w = fx_state_clone.write().await;
                            *w = new_state;
                        }
                        Err(e) => tracing::warn!(error = %format_args!("{e:#}"), "fx.sync_failed"),
                    }
                }
                .instrument(tracing::debug_span!("fx.sync"))
                .await;
            }
        });
    }

    // CARDANO
    let cardano = Arc::new(config.cardano.connect().await?);

    // DB
    let db = Arc::new(konduit_server::db::Db::open(&config.db.path)?);

    // Rails. BLN is included only when an explicit backend is configured.
    let cln = Arc::new(cln::build(config.cln)?);
    let mut rails = konduit_rail::Registry::new();
    rails
        .insert_shared(Arc::clone(&cln))
        .map_err(anyhow::Error::from)?;
    if let Some(bln_client) = config.bln.as_ref().map(|bln| bln.build()).transpose()? {
        let bln = Arc::new(bln_rail::Bln::new(
            Arc::new(konduit_server::bln::StateFx::new(fx_state.clone())),
            bln_client,
        ));
        rails.insert_shared(bln).map_err(anyhow::Error::from)?;
    }
    let rails = Arc::new(rails);
    // Konduit's own invoices, for payments that end here.
    let invoices = Arc::new(konduit_server::Invoices::new(Default::default()));
    let cln_sync = Arc::clone(&cln);
    actix_web::rt::spawn(async move {
        let mut ticker = interval(std::time::Duration::from_secs(5));
        loop {
            ticker.tick().await;
            async {
                for (peer, result) in cln_sync.sync().await {
                    if let Err(error) = result {
                        tracing::warn!(%peer, %error, "cln.sync_failed");
                    }
                }
            }
            .instrument(tracing::debug_span!("cln.sync"))
            .await;
        }
    });

    // Advertise only configured rails; consumers use this as the available set.
    info.tos.rails = rails.names().iter().map(|n| n.to_string()).collect();
    let info = Arc::new(info);
    let margins = konduit_server::Margins::from(&info.tos);

    // ADMIN :: Index
    let index_every = config.admin.every;
    // Each sync also hands the cln rail its outbound channels, as the chain shows them.
    let index = Arc::new(
        index::Index::new(cardano.clone(), db.clone(), info.channel_parameters.clone())
            .with_outbound(Arc::clone(&cln)),
    );
    let sync_index = Arc::clone(&index);

    actix_web::rt::spawn(async move {
        let mut ticker = interval(index_every);
        loop {
            ticker.tick().await;
            // The `index.sync` span and `index.synced` are the index's own.
            if let Err(e) = sync_index.sync().await {
                tracing::warn!(error = %format_args!("{e:#}"), "index.sync_failed");
            }
        }
    });

    // ADMIN :: Tx
    let admin_every = config.admin.every;
    let admin = Arc::new(
        admin::Service::new(
            claimer_config,
            Arc::clone(&rails),
            Arc::clone(&invoices),
            cardano.clone(),
            db.clone(),
        )
        .await?,
    );
    let admin_for_sync = Arc::clone(&admin);

    actix_web::rt::spawn(async move {
        let admin = Arc::clone(&admin_for_sync);
        let mut ticker = interval(admin_every);
        loop {
            ticker.tick().await;
            match admin.sync().await {
                // debug: this fires every tick regardless of activity.
                Ok(_) => tracing::debug!("admin.ticked"),
                Err(e) => {
                    tracing::warn!(error = %format_args!("{e:#}"), "admin.tick_failed")
                }
            }
        }
    });

    // INFO

    let server_data = server::Data::new(
        rails,
        Arc::clone(&invoices),
        db,
        fx_state,
        info,
        margins,
        admin,
    );
    let server = server::Service::new(config.listen, server_data);

    match metrics_server {
        Some(metrics_server) => {
            tokio::try_join!(server.run(), metrics_server)?;
        }
        None => server.run().await?,
    }

    Ok(())
}
