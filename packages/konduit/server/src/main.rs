use clap::Parser;
use konduit_l2_dto::info;
use konduit_server::{admin, args, cln, index, server};
use konduit_tx2::claim::InsufficientTotalGain;
use std::sync::Arc;
use tokio::{sync::RwLock, time::interval};
use tracing::Instrument;
use tracing_subscriber::{EnvFilter, fmt::format::FmtSpan};

/// Narration for request handlers and periodic sync (see
/// `server::data::Data`, `admin::service::Service`) on top of
/// `tracing`. `tracing_subscriber::fmt`'s default `tracing-log` feature
/// already bridges any remaining `log::` records (e.g. actix-web's
/// request-access `Logger` middleware) into this same pipeline, so
/// nothing that used to show under `env_logger` goes dark.
fn init_tracing() {
    // `tracing_subscriber` doesn't auto-detect a non-tty writer, so ANSI
    // color codes would otherwise land raw in process-compose's captured
    // output (its log pane, `process logs`, and the `-L` log file) —
    // readable in a real terminal, noise everywhere else.
    let ansi = std::io::IsTerminal::is_terminal(&std::io::stdout());
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                EnvFilter::new("konduit_server=info,cln_rail=info,actix_web=info")
            }),
        )
        .with_span_events(FmtSpan::NEW)
        .without_time()
        .with_target(false)
        .with_ansi(ansi)
        .compact()
        .init();
}

#[actix_web::main]
async fn main() -> anyhow::Result<()> {
    init_tracing();

    dotenvy::dotenv().ok();
    if std::fs::exists(".env.adaptor")? {
        dotenvy::from_filename(".env.adaptor").map_err(|err| {
            anyhow::anyhow!("{err}").context("failed to load adaptor-specific environment")
        })?;
    }

    let args = args::Args::parse();

    // FX
    let fx_every = args.fx.every;
    let fx_config = fx_client::cli::Config::from_args(args.fx)
        .ok_or_else(|| anyhow::anyhow!("Failed to resolve FX configuration from provided flags"))?;

    let fx_client = fx_config.build()?;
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
                        Err(e) => tracing::error!("background FX update failed: {e}"),
                    }
                }
                .instrument(tracing::debug_span!("fx_sync"))
                .await;
            }
        });
    }

    // CARDANO
    let cardano = Arc::new(args.cardano.build().await?);

    // DB
    let db = Arc::new(args.db.build()?);

    // Rails. BLN is included only when an explicit backend is configured.
    let cln = Arc::new(cln::build(args.cln)?);
    let mut rails = konduit_rail::Registry::new();
    rails
        .insert_shared(Arc::clone(&cln))
        .map_err(anyhow::Error::from)?;
    if let Some(bln_client) = konduit_server::bln::build_client()? {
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
                        tracing::warn!(peer = ?peer, %error, "CLN sync failed");
                    }
                }
            }
            .instrument(tracing::debug_span!("cln_sync"))
            .await;
        }
    });

    let mut info = info::Response::from(args.common.clone());
    // Advertise only configured rails; consumers use this as the available set.
    info.tos.rails = rails.names().iter().map(|n| n.to_string()).collect();
    let info = Arc::new(info);
    let margins = konduit_server::Margins::from(&info.tos);

    // ADMIN :: Index
    let index_every = args.admin.admin_every;
    let index = Arc::new(index::Index::new(
        cardano.clone(),
        db.clone(),
        info.channel_parameters.clone(),
    ));
    let sync_index = Arc::clone(&index);

    actix_web::rt::spawn(async move {
        let mut ticker = interval(index_every);
        loop {
            ticker.tick().await;
            async {
                match sync_index.sync().await {
                    // debug: this fires every tick regardless of activity.
                    Ok(()) => tracing::debug!("index sync ok"),
                    Err(e) => tracing::error!("index sync failed: {e:#}"),
                }
            }
            .instrument(tracing::debug_span!("index_sync"))
            .await;
        }
    });

    // ADMIN :: Tx
    let admin_every = args.admin.admin_every;
    let admin_config = admin::Config::from_args(args.common.clone(), args.admin);
    let admin = Arc::new(
        admin::Service::new(
            admin_config,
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
                Ok(_) => tracing::debug!("admin sync ok"),
                Err(e) => {
                    if let Some(low_gain) = e.downcast_ref::<InsufficientTotalGain>() {
                        if low_gain.gain > 0 {
                            tracing::info!("admin sync skipped: {low_gain}");
                        }
                    } else {
                        tracing::error!("admin sync failed: {e:#}");
                    }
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
    let server = server::Service::new(args.server, server_data);

    server.run().await?;

    Ok(())
}
