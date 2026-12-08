//! The outbound lookup: which peer this rail can reach, and how.
//!
//! Keyed by the peer's verifying key, which for a one-hop rail is also
//! the payee an instruction names. The known keys are config: where a peer
//! is reached. The channels are the chain's: [`crate::Ctx::follow`] adopts
//! the opened channel of ours with each peer, and drops one that ended. A
//! known key with no channel is a peer this rail could pay but cannot yet.
//!
//! Onward routing — a payee that is not the peer — would need a route
//! table rather than a peer table, and this is not one.

use crate::{Channel, channel};
use konduit_core::VerifyingKey;
use serde::{Deserialize, Serialize, de::IgnoredAny};
use std::{
    collections::BTreeMap,
    sync::{Arc, RwLock},
};

/// Who can be reached.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Key -> url. Having a key here is not having a channel.
    pub known_keys: Vec<channel::KnownKey>,
    /// Gone: the channels are found on chain. Read only so a config that still names them
    /// is refused, not silently half-obeyed ([`crate::Config::verify`]).
    #[serde(default, skip_serializing)]
    pub channels: Option<IgnoredAny>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            known_keys: vec![Default::default()],
            channels: None,
        }
    }
}

impl Config {
    /// The known key for `key`, or nothing if it is not one.
    pub fn known(&self, key: &VerifyingKey) -> Option<&channel::KnownKey> {
        self.known_keys.iter().find(|known| &known.key == key)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not a peer: {0:?}")]
    NoRoute(VerifyingKey),
}

#[derive(Default)]
pub struct Channels {
    channels: RwLock<BTreeMap<VerifyingKey, Arc<Channel>>>,
}

impl Channels {
    pub fn new() -> Self {
        Self::default()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<VerifyingKey, Arc<Channel>>> {
        self.channels.read().expect("channels state poisoned")
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, BTreeMap<VerifyingKey, Arc<Channel>>> {
        self.channels.write().expect("channels state poisoned")
    }

    /// Adds or replaces the channel to `key`. Replacing drops whatever
    /// receipt state the old entry held, so this is for a peer whose url
    /// changed or a peer newly configured — not a way to reset a live
    /// channel.
    pub fn upsert(&self, key: VerifyingKey, channel: Channel) -> Option<Arc<Channel>> {
        self.write().insert(key, Arc::new(channel))
    }

    pub fn remove(&self, key: &VerifyingKey) -> Option<Arc<Channel>> {
        self.write().remove(key)
    }

    pub fn get(&self, peer: &VerifyingKey) -> Result<Arc<Channel>, Error> {
        self.read().get(peer).cloned().ok_or(Error::NoRoute(*peer))
    }

    pub fn contains(&self, peer: &VerifyingKey) -> bool {
        self.read().contains_key(peer)
    }

    /// A snapshot, so a caller can iterate without holding the lock.
    pub fn all(&self) -> Vec<(VerifyingKey, Arc<Channel>)> {
        self.read().iter().map(|(k, v)| (*k, v.clone())).collect()
    }

    /// The peers this rail can pay, as an admin query answers it.
    pub fn peers(&self) -> Vec<VerifyingKey> {
        self.read().keys().copied().collect()
    }
}
