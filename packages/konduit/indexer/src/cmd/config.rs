//! The indexer's config, read with `konduit_config`: `--config` TOML files, then env under
//! [`ENV_PREFIX`] (`__` between nested keys), e.g. `KONDUIT_INDEXER_DB__PATH`.

use serde::Deserialize;
use std::path::PathBuf;

pub const ENV_PREFIX: &str = "KONDUIT_INDEXER_";
pub const DEFAULT_FILE: &str = "konduit-indexer.toml";

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct Config {
    pub kupo_url: String,
    pub db: Db,
    /// Rollback-reconciliation retries before the indexer errors out and exits.
    pub max_retries: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            kupo_url: "http://127.0.0.1:1442".to_string(),
            db: Db::default(),
            max_retries: 5,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct Db {
    /// The SQLite file. Created if it doesn't exist.
    pub path: PathBuf,
    /// In memory instead, ignoring `path`: for tests and single-pass smoke runs.
    pub in_memory: bool,
}

impl Default for Db {
    fn default() -> Self {
        Self {
            path: "konduit.sqlite3".into(),
            in_memory: false,
        }
    }
}
