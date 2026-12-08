//! What a command runs on: a [`Session`] over the state files, saving the cache and history
//! when it is dropped (the cheque book records itself as it changes), and the chain connector
//! for commands that need none.

use crate::{state, store};
use anyhow::anyhow;
use cardano_connector::CardanoConnector;
use cardano_sdk::transaction::state::ReadyForSigning;
use cardano_sdk::{Credential, Input, Network, Output, ProtocolParameters, Transaction};
use cardano_wallet::Embedded;
use http_client::transport;
use konduit_client::session::Session;
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

pub type Reqwest = transport::Reqwest;

pub fn transport() -> Reqwest {
    transport::Reqwest::new(Some(web_time::Duration::from_secs(10)))
}

pub fn client_json(base_url: String) -> http_client::Client<Reqwest, http_client::codec::Json> {
    http_client::Client::new(transport(), http_client::codec::Json, base_url)
}

/// The chain connector for commands that never touch the chain: a session
/// wants one, and those commands have no use for it.
pub struct Offline;

fn offline() -> anyhow::Error {
    anyhow!("this command runs without a chain backend; use an `l1` command for chain access")
}

impl CardanoConnector for Offline {
    fn network(&self) -> Network {
        Network::MAINNET
    }

    async fn health(&self) -> anyhow::Result<String> {
        Err(offline())
    }

    async fn protocol_parameters(&self) -> anyhow::Result<ProtocolParameters> {
        Err(offline())
    }

    async fn utxos_at(
        &self,
        _payment: &Credential,
        _delegation: Option<&Credential>,
    ) -> anyhow::Result<BTreeMap<Input, Output>> {
        Err(offline())
    }

    async fn submit(&self, _transaction: &Transaction<ReadyForSigning>) -> anyhow::Result<()> {
        Err(offline())
    }
}

/// A snapshot kept in a file: where, and what it held when loaded (so an unchanged one is not
/// rewritten).
pub struct Snapshot {
    path: PathBuf,
    format: state::Format,
    loaded: Vec<u8>,
}

impl Snapshot {
    /// Loads the snapshot at `path`, or `T::default()` if there is none. One that won't decode
    /// is dropped if `forgiving` (it only saves asking), else refused (it's the user's).
    pub fn load<T>(path: &std::path::Path, forgiving: bool) -> anyhow::Result<(T, Self)>
    where
        T: Default + state::Stored,
    {
        // A format this build lacks is refused, forgiving or not: never misread, never lost.
        let format = state::Format::of(path)?;
        let empty = || {
            let value = T::default();
            let loaded = state::encode(format, &value).unwrap_or_default();
            (value, loaded)
        };
        let (value, loaded) = match std::fs::read(path) {
            Ok(bytes) => match state::decode::<T>(format, &bytes) {
                Ok(value) => (value, bytes),
                Err(e) if forgiving => {
                    tracing::warn!(path = %path.display(), error = %format_args!("{e:#}"), "store.discarded");
                    empty()
                }
                Err(e) => return Err(anyhow!("{} is unreadable: {e:#}", path.display())),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => empty(),
            Err(e) if forgiving => {
                tracing::warn!(path = %path.display(), error = %e, "store.discarded");
                empty()
            }
            Err(e) => return Err(anyhow!("reading {}: {e}", path.display())),
        };
        Ok((
            value,
            Self {
                path: path.to_path_buf(),
                format,
                loaded,
            },
        ))
    }

    fn save<T: state::Stored>(&self, value: &T) -> anyhow::Result<()> {
        let bytes = state::encode(self.format, value)?;
        if bytes == self.loaded {
            return Ok(());
        }
        store::write_atomic(&self.path, &bytes)
    }
}

/// A session that saves the cache when it is done with: it is only a snapshot, and a command
/// is one run. (The cheque book is not: it is recorded as it changes. The config is never
/// written by a session: the adaptors it knows come from the TOML.)
pub struct Kept<C: CardanoConnector> {
    pub session: Session<Arc<C>, Reqwest, Embedded<C>>,
    pub cache: Snapshot,
    pub history: Snapshot,
    pub queue: Snapshot,
}

impl<C: CardanoConnector> std::ops::Deref for Kept<C> {
    type Target = Session<Arc<C>, Reqwest, Embedded<C>>;
    fn deref(&self) -> &Self::Target {
        &self.session
    }
}

impl<C: CardanoConnector> std::ops::DerefMut for Kept<C> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.session
    }
}

impl<C: CardanoConnector> Drop for Kept<C> {
    fn drop(&mut self) {
        if let Err(e) = self.cache.save(self.session.cache()) {
            tracing::warn!(
                path = %self.cache.path.display(),
                error = %format_args!("{e:#}"),
                "store.cache_save_failed"
            );
        }
        if let Err(e) = self.history.save(self.session.history()) {
            tracing::warn!(
                path = %self.history.path.display(),
                error = %format_args!("{e:#}"),
                "store.history_save_failed"
            );
        }
        if let Err(e) = self.queue.save(self.session.queued()) {
            tracing::warn!(
                path = %self.queue.path.display(),
                error = %format_args!("{e:#}"),
                "store.queue_save_failed"
            );
        }
    }
}
