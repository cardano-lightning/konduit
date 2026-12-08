//! The client's config, read with `konduit_config`: `--config` TOML files, then env under
//! [`ENV_PREFIX`] (`__` between nested keys). Secrets go in files, by `<name>_file`, which
//! works inside `[keys]` too:
//!
//! ```toml
//! wallet_key_file = "secrets/fuel.sk"      # required; or `wallet_key`. Never taken from [keys]
//!
//! [keys]                                    # signing keys: one or more, named
//! alice_file = "secrets/alice.sk"           # or `alice = "<hex>"`
//!
//! [adaptors.gateway]                        # named adaptors: one or more
//! url = "http://127.0.0.1:5663"
//!
//! [cardano]
//! backend = "kupo-node"
//! kupo_uri = "http://127.0.0.1:1443"
//! socket = ".run/testnet/state-cluster9/bft1.socket"
//! network_magic = 42
//!
//! [state]
//! cheque_book = ".konduit/cheque-book.cbor"   # unrecoverable: back it up
//! cache       = ".konduit/cache.cbor"         # recoverable: delete any time
//! history     = ".konduit/history.cbor"       # unrecoverable, not critical
//! queue       = ".konduit/queue.cbor"         # what l1 submit will send: user intent
//!
//! [policy]
//! max_fee = 5000                              # lovelace: pay a quote this cheap without asking
//! squash = "auto"                             # squash before paying, sign proposals: unasked
//! ```
//!
//! For a one-off, env: `KONDUIT_CLIENT_ADAPTORS__GATEWAY__URL=... konduit-client-cli adaptor info`.
//!
//! The file is only ever written by explicit commands (`init`, `adaptor add|del`): see
//! [`crate::edit`].

use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use cardano_sdk::{Address, SigningKey, address::kind::Shelley};
use konduit_client::config::Config as AdaptorUrls;
use konduit_config::duration;
use konduit_tx2::queue::BuildConfig;
use serde::Deserialize;

pub const ENV_PREFIX: &str = "KONDUIT_CLIENT_";
pub const DEFAULT_FILE: &str = "konduit-client.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Pays for L1 txs (fuel, collateral, change). Required, even if it is one of the keys.
    pub wallet_key: SigningKey,
    /// Signing keys, by name: they own the channels.
    #[serde(default)]
    pub keys: BTreeMap<String, SigningKey>,
    /// Konduit servers, by name.
    #[serde(default)]
    pub adaptors: BTreeMap<String, Adaptor>,
    /// Hosts the konduit validator's reference script. Default: an adaptor's info says.
    #[serde(default)]
    pub ref_script_host: Option<Address<Shelley>>,
    /// The chain backend. Only the L1 commands need it.
    #[serde(default)]
    pub cardano: Option<crate::connector::Config>,
    #[serde(default)]
    pub state: State,
    #[serde(default)]
    pub l1: L1,
    #[serde(default)]
    pub tx: BuildConfig,
    /// When a payment goes ahead without asking.
    #[serde(default)]
    pub policy: crate::policy::Policy,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adaptor {
    pub url: String,
}

/// The named adaptors alone: what `adaptor list` reads, without needing the rest valid.
#[derive(Debug, Default, Deserialize)]
pub struct AdaptorsOnly {
    #[serde(default)]
    pub adaptors: BTreeMap<String, Adaptor>,
}

/// What's kept on disk, relative to the working directory. Each file's format follows its
/// extension: `.json`, `.toml` (the `human` feature), else CBOR ([`crate::state::Format`]).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct State {
    /// The signed cheques. It stops the same invoice being paid twice: back it up.
    pub cheque_book: PathBuf,
    /// What we've learned: adaptor info, and a snapshot of each channel. Losing it only
    /// costs a refetch.
    pub cache: PathBuf,
    /// Events. Not recoverable, not critical.
    pub history: PathBuf,
    /// What's queued for L1, and the txs submitted from it not yet seen landing. The
    /// user's intent: not rebuilt from the chain.
    pub queue: PathBuf,
}

impl Default for State {
    fn default() -> Self {
        Self {
            cheque_book: ".konduit/cheque-book.cbor".into(),
            cache: ".konduit/cache.cbor".into(),
            history: ".konduit/history.cbor".into(),
            queue: ".konduit/queue.cbor".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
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

    /// Each adaptor's name and url, the url normalised.
    pub fn adaptor_urls(&self) -> BTreeMap<String, String> {
        named_urls(&self.adaptors)
    }

    /// What a session is given: the urls of the named adaptors.
    pub fn session_adaptors(&self) -> AdaptorUrls {
        let mut urls = AdaptorUrls::default();
        for url in self.adaptor_urls().values() {
            urls.add(url);
        }
        urls
    }
}

pub fn named_urls(adaptors: &BTreeMap<String, Adaptor>) -> BTreeMap<String, String> {
    adaptors
        .iter()
        .map(|(name, a)| (name.clone(), AdaptorUrls::normalize(&a.url)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const NO_ENV: &str = "KONDUIT_CLIENT_TEST_UNSET_";
    const KEY_A: &str = "0101010101010101010101010101010101010101010101010101010101010101";
    const KEY_W: &str = "0202020202020202020202020202020202020202020202020202020202020202";

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("client-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("secrets")).unwrap();
        std::fs::write(d.join("secrets/alice.sk"), format!("{KEY_A}\n")).unwrap();
        std::fs::write(d.join("secrets/fuel.sk"), format!("{KEY_W}\n")).unwrap();
        d
    }

    fn load(dir: &Path, toml: &str) -> Result<Config, konduit_config::Error> {
        let path = dir.join("konduit-client.toml");
        std::fs::write(&path, toml).unwrap();
        konduit_config::Sources::new([path], NO_ENV).load()
    }

    fn vk(hex: &str) -> String {
        let key: SigningKey = serde_json::from_value(serde_json::json!(hex)).unwrap();
        key.to_verification_key().to_string()
    }

    /// The documented example, with a trailing slash on one url (normalised away).
    const EXAMPLE: &str = r#"
wallet_key_file = "secrets/fuel.sk"      # required; or `wallet_key`. Never taken from [keys]

[keys]                                    # signing keys: one or more, named
alice_file = "secrets/alice.sk"           # or `alice = "<hex>"`

[adaptors.gateway]                        # named adaptors: one or more
url = "http://127.0.0.1:5663"

[adaptors.merchant]
url = "http://127.0.0.1:5664/"

[cardano]
backend = "kupo-node"
kupo_uri = "http://127.0.0.1:1443"
socket = ".run/testnet/state-cluster9/bft1.socket"
network_magic = 42

[state]
cheque_book = ".konduit/cheque-book.cbor"   # unrecoverable: back it up
cache       = ".konduit/cache.cbor"         # recoverable: delete any time
history     = ".konduit/history.cbor"       # unrecoverable, not critical: drain or prune
queue       = ".konduit/queue.cbor"         # what l1 submit will send: user intent
"#;

    #[test]
    fn the_example_parses() {
        let d = dir("example");
        let config = load(&d, EXAMPLE).unwrap();
        assert_eq!(
            config.wallet_key.to_verification_key().to_string(),
            vk(KEY_W)
        );
        assert_eq!(config.keys.len(), 1);
        assert_eq!(
            config.keys["alice"].to_verification_key().to_string(),
            vk(KEY_A)
        );
        assert_eq!(
            config.adaptor_urls(),
            BTreeMap::from([
                ("gateway".into(), "http://127.0.0.1:5663".into()),
                ("merchant".into(), "http://127.0.0.1:5664".into()),
            ])
        );
        assert_eq!(
            config.session_adaptors().urls(),
            ["http://127.0.0.1:5663", "http://127.0.0.1:5664"]
        );
        assert!(config.cardano.is_some());
        assert_eq!(config.state, State::default());
        assert_eq!(config.state.history, PathBuf::from(".konduit/history.cbor"));
    }

    #[test]
    fn defaults_fill_what_is_left_out() {
        let d = dir("defaults");
        let config = load(&d, &format!("wallet_key = \"{KEY_W}\"\n")).unwrap();
        assert!(config.keys.is_empty() && config.adaptors.is_empty());
        assert!(config.cardano.is_none());
        assert_eq!(config.state, State::default());
    }

    #[test]
    fn a_missing_wallet_is_an_error_even_with_keys() {
        let d = dir("no-wallet");
        let err = load(&d, &format!("[keys]\nalice = \"{KEY_A}\"\n"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("wallet_key"), "{err}");
    }

    #[test]
    fn file_refs_work_inside_keys() {
        let d = dir("keys-file");
        let config = load(
            &d,
            &format!(
                "wallet_key = \"{KEY_W}\"\n[keys]\nalice_file = \"secrets/alice.sk\"\nbob = \"{KEY_W}\"\n"
            ),
        )
        .unwrap();
        assert_eq!(
            config.keys["alice"].to_verification_key().to_string(),
            vk(KEY_A)
        );
        assert_eq!(
            config.keys["bob"].to_verification_key().to_string(),
            vk(KEY_W)
        );
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let d = dir("unknown");
        for extra in [
            "tag = \"@old\"\n",
            "server_url = \"http://x\"\n",
            "[store]\nconfig = \"x\"\n",
            "[state]\nconfig = \"x\"\n",
            "[adaptors.a]\nurl = \"http://x\"\nkey = \"y\"\n",
            "[l1]\nwindo = \"1m\"\n",
        ] {
            let err = load(&d, &format!("wallet_key = \"{KEY_W}\"\n{extra}"));
            assert!(err.is_err(), "accepted: {extra}");
        }
    }
}
