//! The client's config, read with `konduit_config`: `--config` TOML files, then env under
//! [`ENV_PREFIX`] (`__` between nested keys). Secrets go in files, by `<name>_file`:
//!
//! ```toml
//! signing_key_file = "secrets/consumer.key"
//! tag = "@consumer"            # or hex: "636f6e73756d6572"
//! server_url = "http://127.0.0.1:5663"
//!
//! [cardano]
//! backend = "kupo-node"
//! socket = "/run/cardano-node/node.socket"
//! network = "preview"
//! ```
//!
//! For a one-off, env: `KONDUIT_CLIENT_SERVER_URL=... konduit-client-cli l1 open 10000000`.

use std::{path::PathBuf, time::Duration};

use cardano_sdk::{Address, SigningKey, address::kind::Shelley};
use konduit_config::duration;
use konduit_core::Tag;
use konduit_tx2::queue::BuildConfig;
use serde::Deserialize;

pub const ENV_PREFIX: &str = "KONDUIT_CLIENT_";
pub const DEFAULT_FILE: &str = "konduit-client.toml";

#[derive(Debug, Deserialize)]
pub struct Config {
    /// Owns the channels.
    pub signing_key: SigningKey,
    /// Pays for L1 txs (fuel, collateral, change). Default: the signing key.
    #[serde(default)]
    pub wallet_key: Option<SigningKey>,
    /// Hex, or text after `@`. With the signing key, names the channel.
    #[serde(deserialize_with = "konduit_config::bytes::deserialize")]
    pub tag: Tag,
    /// A Konduit server. Added to the known adaptors if new, and used for the command:
    /// required by `l1 open`; other commands go by the channel's chosen adaptor without it.
    #[serde(default)]
    pub server_url: Option<String>,
    /// Hosts the konduit validator's reference script. Default: an adaptor's info says.
    #[serde(default)]
    pub ref_script_host: Option<Address<Shelley>>,
    /// The chain backend. Only the L1 commands need it.
    #[serde(default)]
    pub cardano: Option<crate::connector::Config>,
    #[serde(default)]
    pub store: Store,
    #[serde(default)]
    pub l1: L1,
    #[serde(default)]
    pub tx: BuildConfig,
}

/// What's kept on disk, relative to the working directory.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Store {
    /// The adaptors we know (their urls). Losing it only means adding them again.
    pub config: PathBuf,
    /// What we've learned: adaptor info, which channels the chain shows and which adaptor
    /// serves each, and activity logs. Losing it only costs a refetch.
    pub cache: PathBuf,
    /// The signed cheques. It stops the same invoice being paid twice, so it must persist.
    pub cheque_book: PathBuf,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            config: ".konduit-config.cbor".into(),
            cache: ".konduit-cache.cbor".into(),
            cheque_book: ".konduit-cheque-book.cbor".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct L1 {
    /// How far either side of now an L1 tx is valid. Within the node's ledger horizon.
    #[serde(with = "duration")]
    pub window: Duration,
}

impl Default for L1 {
    fn default() -> Self {
        let window = konduit_client::l1::Tuning::default().window;
        Self { window: *window }
    }
}

impl Config {
    pub fn l1_tuning(&self) -> konduit_client::l1::Tuning {
        konduit_client::l1::Tuning {
            window: konduit_core::Duration(self.l1.window),
            build: self.tx.clone(),
        }
    }
}
