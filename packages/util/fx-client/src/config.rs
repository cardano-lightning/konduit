use crate::{Api, BaseCurrency, binance, coin_gecko, fixed, kraken};
use serde::Deserialize;

/// Which source gives the rates. As config: `source = "fixed"` (or `binance`, `coin-gecko`,
/// `kraken`), beside the source's own fields.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "source", rename_all = "kebab-case")]
pub enum Config {
    Binance {
        #[serde(default)]
        base: BaseCurrency,
    },
    CoinGecko {
        #[serde(default)]
        base: BaseCurrency,
        /// None: the public API.
        #[serde(default)]
        token: Option<String>,
    },
    Fixed {
        #[serde(default)]
        base: BaseCurrency,
        #[cfg_attr(
            feature = "config",
            serde(deserialize_with = "konduit_config::num::deserialize")
        )]
        bitcoin: f64,
        #[cfg_attr(
            feature = "config",
            serde(deserialize_with = "konduit_config::num::deserialize")
        )]
        ada: f64,
    },
    Kraken {
        #[serde(default)]
        base: BaseCurrency,
    },
}

impl Config {
    pub fn build(self) -> anyhow::Result<Box<dyn Api + Send + Sync>> {
        match self {
            Config::Binance { base } => Ok(Box::new(binance::Client::new(base)?)),
            Config::CoinGecko { base, token } => Ok(Box::new(coin_gecko::Client::new(base, token))),
            Config::Fixed { base, bitcoin, ada } => {
                Ok(Box::new(fixed::Client::new(base, bitcoin, ada)))
            }
            Config::Kraken { base } => Ok(Box::new(kraken::Client::new(base))),
        }
    }
}
