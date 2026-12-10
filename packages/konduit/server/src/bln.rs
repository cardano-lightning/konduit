use konduit_config::duration;
use konduit_rail::fx::{self, Fx};
use serde::Deserialize;
use std::{sync::Arc, time::Duration};
use tokio::sync::RwLock;

/// The BLN node: `backend = "lnd"` or `"cln"`, beside its own fields. Secrets by file:
/// `macaroon_file` (hex), `tls_certificate_file` (PEM), `rune_file`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "backend", rename_all = "kebab-case")]
pub enum Config {
    Lnd {
        url: String,
        /// Hex.
        macaroon: String,
        /// PEM. Absent: the system's roots.
        #[serde(default)]
        tls_certificate: Option<String>,
        #[serde(default = "default_block_time", with = "duration")]
        block_time: Duration,
        #[serde(
            default = "default_min_cltv",
            deserialize_with = "konduit_config::num::deserialize"
        )]
        min_cltv: u64,
        #[serde(
            default = "default_max_cache_size",
            deserialize_with = "konduit_config::num::deserialize"
        )]
        max_cache_size: usize,
    },
    Cln {
        url: String,
        rune: String,
        #[serde(default = "default_block_time", with = "duration")]
        block_time: Duration,
    },
}

fn default_block_time() -> Duration {
    Duration::from_secs(600)
}

fn default_min_cltv() -> u64 {
    84
}

fn default_max_cache_size() -> usize {
    1000
}

impl Config {
    pub fn build(&self) -> Result<Arc<dyn bln_client::Api>, crate::Error> {
        Ok(match self.clone() {
            Self::Lnd {
                url,
                macaroon,
                tls_certificate,
                block_time,
                min_cltv,
                max_cache_size,
            } => {
                let macaroon = macaroon
                    .parse::<bln_client::lnd::Macaroon>()
                    .map_err(|e| crate::Error::Bln(format!("macaroon: {e}")))?;
                Arc::new(
                    bln_client::lnd::Client::try_from(bln_client::lnd::Config::new(
                        url,
                        macaroon,
                        block_time,
                        min_cltv,
                        tls_certificate.map(String::into_bytes),
                        max_cache_size,
                    ))
                    .map_err(|e| crate::Error::Bln(e.to_string()))?,
                )
            }
            Self::Cln {
                url,
                rune,
                block_time,
            } => Arc::new(
                bln_client::cln::Client::new(url, rune, block_time)
                    .map_err(|e| crate::Error::Bln(e.to_string()))?,
            ),
        })
    }
}

/// FX service backed by the server's periodically refreshed ADA/BTC state.
pub struct StateFx {
    state: Arc<RwLock<fx_client::State>>,
}

impl StateFx {
    pub fn new(state: Arc<RwLock<fx_client::State>>) -> Self {
        Self { state }
    }
}

impl Fx for StateFx {
    fn inbound_to_outbound<'a>(
        &'a self,
        amount: u64,
    ) -> konduit_rail::BoxFuture<'a, Result<u64, fx::Error>> {
        Box::pin(async move {
            self.state
                .read()
                .await
                .lovelace_to_msat(amount)
                .map_err(conversion_error)
        })
    }

    fn outbound_to_inbound<'a>(
        &'a self,
        amount: u64,
    ) -> konduit_rail::BoxFuture<'a, Result<u64, fx::Error>> {
        Box::pin(async move {
            self.state
                .read()
                .await
                .msat_to_lovelace(amount)
                .map_err(conversion_error)
        })
    }
}

fn conversion_error(error: fx_client::Error) -> fx::Error {
    match error {
        fx_client::Error::InvalidAmount(detail) => fx::Error::Invalid(detail),
        other => fx::Error::Unavailable(other.to_string()),
    }
}
