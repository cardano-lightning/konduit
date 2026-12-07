//! The server's config, read with `konduit_config`: TOML files, then env under
//! [`ENV_PREFIX`] (`__` between nested keys). Secrets go in files, by `<name>_file`:
//!
//! ```toml
//! signing_key_file = "secrets/adaptor.key"
//! host_address = "addr_test1..."
//! listen = "0.0.0.0:5663"
//!
//! [cardano]
//! backend = "blockfrost"
//! project_id_file = "secrets/blockfrost"
//!
//! [fx]
//! source = "binance"
//! every = "60s"
//! ```
//!
//! Everything else has a default: see each section's `Default`.

use std::{path::PathBuf, time::Duration};

use cardano_sdk::{Address, SigningKey, VerificationKey, address::kind};
use konduit_claim::{claimer, decide, state};
use konduit_config::duration;
use konduit_l2_dto::{AdaptorChannelParameters, info};
use konduit_tx2::{KONDUIT_VALIDATOR, queue::BuildConfig};
use serde::Deserialize;

use crate::time::to_konduit_duration as konduit;

pub const ENV_PREFIX: &str = "KONDUIT_SERVER_";
pub const DEFAULT_FILE: &str = "konduit-server.toml";

#[derive(Debug, Deserialize)]
pub struct Config {
    /// The adaptor's key: its channels' key, and the wallet its claims spend from.
    pub signing_key: SigningKey,
    /// Where the konduit validator's reference script lives.
    pub host_address: Address<kind::Shelley>,
    /// `host:port` to serve on.
    #[serde(default = "Config::default_listen")]
    pub listen: String,
    #[serde(default)]
    pub terms: Terms,
    pub cardano: crate::cardano::Config,
    #[serde(default)]
    pub db: Db,
    #[serde(default)]
    pub admin: Admin,
    #[serde(default)]
    pub tx: BuildConfig,
    pub fx: Fx,
    /// The CLN rail. Absent: a rail that reaches no one.
    #[serde(default)]
    pub cln: Option<cln_rail::Config>,
    /// The BLN rail. Absent: no BLN rail, and none advertised.
    #[serde(default)]
    pub bln: Option<crate::bln::Config>,
    #[serde(default)]
    pub telemetry: Telemetry,
}

impl Config {
    fn default_listen() -> String {
        "127.0.0.1:5663".to_string()
    }

    pub fn claimer(&self) -> claimer::Config {
        claimer::Config {
            wallet: self.signing_key.clone(),
            host_address: self.host_address.clone(),
            state: state::Config {
                decide: decide::Config {
                    min_single: self.admin.min_single,
                    min_total: self.admin.min_total,
                    panic_respond: konduit(self.admin.panic_respond),
                },
                window: konduit(self.admin.window),
                grace: konduit(self.admin.grace),
            },
            build: self.tx.clone(),
        }
    }

    pub fn info(&self) -> info::Response<info::TxHelp> {
        info::Response {
            tos: info::TosInfo {
                flat_fee: self.terms.fee,
                time_margin: konduit(self.terms.time_margin),
                // Filled in once the registry is built: which rails are configured.
                rails: Vec::new(),
            },
            tx_help: info::TxHelp {
                host_address: self.host_address.to_string(),
                validator: <[u8; 28]>::from(KONDUIT_VALIDATOR.hash),
            },
            channel_parameters: AdaptorChannelParameters {
                adaptor_key: VerificationKey::from(&self.signing_key).into(),
                close_period: konduit(self.terms.close_period),
                tag_length: self.terms.tag_length,
            },
        }
    }
}

/// What the adaptor offers consumers, as `/info` advertises it.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Terms {
    /// (Min) close period of channels.
    #[serde(with = "duration")]
    pub close_period: Duration,
    /// (Max) tag length, to keep channel tags short.
    pub tag_length: usize,
    /// Flat fee per payment, in the channel's currency (e.g. lovelace).
    pub fee: u64,
    /// How much sooner than the inbound cheque the outbound commitment must resolve, leaving
    /// the adaptor time to act.
    #[serde(with = "duration")]
    pub time_margin: Duration,
}

impl Default for Terms {
    fn default() -> Self {
        Self {
            close_period: Duration::from_secs(24 * 60 * 60),
            tag_length: 32,
            fee: 1000,
            time_margin: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Db {
    pub path: PathBuf,
}

impl Default for Db {
    fn default() -> Self {
        Self {
            path: "konduit.db".into(),
        }
    }
}

/// The background index sync and claims.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Admin {
    /// How often the index syncs and claims run.
    #[serde(with = "duration")]
    pub every: Duration,
    /// Claim a channel once it owes at least this much.
    pub min_single: u64,
    /// Claim once all channels together owe at least this much.
    pub min_total: u64,
    /// How long before a closed channel's close period is up the adaptor responds anyway,
    /// while the channel still backs the server. Once it doesn't, it responds at once.
    #[serde(with = "duration")]
    pub panic_respond: Duration,
    /// How far ahead a claim tx stays valid. Inside the node's ledger horizon.
    #[serde(with = "duration")]
    pub window: Duration,
    /// How long past its window a sent claim may still show before it's taken as dead.
    #[serde(with = "duration")]
    pub grace: Duration,
}

impl Default for Admin {
    fn default() -> Self {
        Self {
            every: Duration::from_secs(10 * 60),
            min_single: 1000,
            min_total: 1_000_000,
            panic_respond: Duration::from_secs(60 * 60),
            window: Duration::from_secs(30),
            grace: Duration::from_secs(60),
        }
    }
}

/// Metrics. Served apart from `listen`, so they need not be public.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Telemetry {
    /// `host:port` to serve `GET /metrics` on. Unset: not served.
    pub listen: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Fx {
    /// How often rates are refreshed. 0: fetched once, at start.
    #[serde(default, with = "duration")]
    pub every: Duration,
    #[serde(flatten)]
    pub source: fx_client::Config,
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";
    const HOST: &str = "addr_test1vrpynvza5vswczszkjhe5cvqz2awmzukf84xa5wway8durqpmfm2m";

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "konduit-server-config-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("secrets")).unwrap();
        d
    }

    fn load(dir: &std::path::Path, toml: &str) -> Result<Config, konduit_config::Error> {
        let path = dir.join("server.toml");
        std::fs::write(&path, toml).unwrap();
        konduit_config::Sources::new([path], "KONDUIT_SERVER_TEST_UNSET_").load()
    }

    #[test]
    fn a_minimal_config_loads_with_secrets_by_file() {
        let d = dir("minimal");
        std::fs::write(d.join("secrets/adaptor.key"), format!("{KEY}\n")).unwrap();
        let config = load(
            &d,
            &format!(
                r#"
signing_key_file = "secrets/adaptor.key"
host_address = "{HOST}"

[cardano]
backend = "kupo-node"
socket = "/tmp/node.socket"
network_magic = 42

[fx]
source = "fixed"
bitcoin = 60000
ada = 0.5

[bln]
backend = "cln"
url = "http://127.0.0.1:3010"
rune = "abc"
"#
            ),
        )
        .unwrap();
        assert_eq!(config.listen, "127.0.0.1:5663");
        assert_eq!(config.telemetry.listen, None);
        assert_eq!(config.admin.window, Duration::from_secs(30));
        assert_eq!(config.tx, BuildConfig::default());
        assert!(matches!(
            config.cardano,
            crate::cardano::Config::KupoNode {
                network_magic: 42,
                ..
            }
        ));
        assert!(matches!(config.fx.source, fx_client::Config::Fixed { .. }));
        assert!(matches!(config.bln, Some(crate::bln::Config::Cln { .. })));
        assert_eq!(
            VerificationKey::from(&config.signing_key),
            VerificationKey::from(&SigningKey::from([1; 32]))
        );
    }

    #[test]
    fn a_backend_names_what_it_misses() {
        let d = dir("missing");
        let err = load(
            &d,
            &format!(
                r#"
signing_key = "{KEY}"
host_address = "{HOST}"
cardano.backend = "utxorpc"
cardano.uri = "http://127.0.0.1:50051"
fx.source = "binance"
"#
            ),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("network"), "{err}");
    }
}
