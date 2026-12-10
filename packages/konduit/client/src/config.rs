//! What a consumer is told, and never writes: its named adaptors, its keys, how L1 txs are
//! made, and what goes ahead unasked. Part of a [`crate::Ctx`].
//!
//! An adaptor is a name and a url. A channel's adaptor is the named adaptor whose `/info` (as
//! cached) has the channel's key; two names with one key is an error ([`NoAdaptor::Several`]).

use crate::{
    cache::Cache,
    core::{Address, Keytag, address::kind},
    keyring::Keyring,
    l1,
    policy::Policy,
    resolve::{self, Candidate, Opening},
    state::State,
    view::{self, ChannelRef, Entry, QueueView, Sent, Step},
};
use konduit_core::VerifyingKey;
use konduit_tx2::{Ref, queue::Batch};
use std::collections::BTreeMap;

pub struct Config {
    /// The named adaptors: name → url (normalised).
    pub adaptors: BTreeMap<String, String>,
    /// The keys we sign with, and so which channels are ours: held, never recorded.
    pub keyring: Keyring,
    pub l1_tuning: l1::Tuning,
    /// Where the konduit validator is deployed, if it's been said. Otherwise an adaptor's
    /// `/info` is asked.
    pub host_address: Option<Address<kind::Shelley>>,
    /// What goes ahead unasked.
    pub policy: Policy,
}

/// Why no one adaptor serves a channel.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NoAdaptor {
    #[error("channel {keytag} is not known: the chain hasn't shown it")]
    Unknown { keytag: Keytag },
    #[error(
        "channel {keytag} is with adaptor key {key}, which no named adaptor has{}",
        if unreachable.is_empty() { String::new() } else { format!(" (unreachable: {})", unreachable.join(", ")) }
    )]
    Missing {
        keytag: Keytag,
        key: VerifyingKey,
        unreachable: Vec<String>,
    },
    #[error("channel {keytag} is with adaptor key {key}, which several named adaptors have ({}): name each adaptor once", names.join(", "))]
    Several {
        keytag: Keytag,
        key: VerifyingKey,
        names: Vec<String>,
    },
}

/// Urls are compared without a trailing slash, so `http://a/` and `http://a` are one adaptor.
pub fn normalize(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

impl Config {
    /// `adaptors`: name → url. L1 tuning and policy as default, no host address.
    pub fn new(adaptors: BTreeMap<String, String>, keyring: Keyring) -> Self {
        Self {
            adaptors: adaptors
                .into_iter()
                .map(|(n, u)| (n, normalize(&u)))
                .collect(),
            keyring,
            l1_tuning: l1::Tuning::default(),
            host_address: None,
            policy: Policy::default(),
        }
    }

    pub fn url(&self, name: &str) -> Result<String, resolve::Error> {
        resolve::named(&self.adaptors, Some(name), "adaptor", "adaptor").map(|(_, url)| url)
    }

    /// The adaptor named, or the only one: its name and url.
    pub fn adaptor(&self, given: Option<&str>) -> Result<(String, String), resolve::Error> {
        resolve::named(&self.adaptors, given, "adaptor", "adaptor")
    }

    /// The named key given, or the only one: its name and key.
    pub fn key(&self, given: Option<&str>) -> Result<(String, VerifyingKey), resolve::Error> {
        resolve::named(&self.keyring.named(), given, "signing key", "key")
    }

    /// Our channels, as cached.
    pub fn candidates(&self, cache: &Cache) -> Vec<Candidate> {
        cache
            .snapshots()
            .filter(|(keytag, _)| self.keyring.has(&keytag.split().0))
            .map(|(keytag, snapshot)| Candidate {
                at: self.channel_ref(cache, keytag, None),
                stage: snapshot.l1.stage.label().to_string(),
            })
            .collect()
    }

    /// What's on the queue: sent (with their tx), then queued.
    pub fn on_queue(&self, state: &State) -> Vec<(Entry, Option<String>)> {
        let view = self.queue_view(state);
        let sent = view.in_flight.into_iter().flat_map(|sent| {
            let txid = sent.txid;
            sent.carried
                .into_iter()
                .map(move |e| (e, Some(txid.clone())))
        });
        let queued = view.queued.into_iter().map(|e| (e, None));
        sent.chain(queued).collect()
    }

    /// The opens not on chain yet: sent (with their tx), then queued.
    pub fn opening(&self, state: &State) -> Vec<Opening> {
        self.on_queue(state)
            .into_iter()
            .filter(|(e, _)| matches!(e.step, Step::Open { .. }))
            .map(|(e, txid)| Opening {
                keytag: e.channel.keytag,
                tag: e.channel.tag,
                txid,
            })
            .collect()
    }

    /// The named adaptors whose cached info has `key`.
    fn named_with_key(&self, cache: &Cache, key: &VerifyingKey) -> Vec<String> {
        self.adaptors
            .iter()
            .filter(|(_, url)| cache.info(url).is_some_and(|i| i.adaptor_key() == *key))
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// The name of the adaptor serving `keytag`, by what's cached.
    pub fn adaptor_of(&self, cache: &Cache, keytag: &Keytag) -> Result<String, NoAdaptor> {
        let key = cache
            .snapshot(keytag)
            .ok_or_else(|| NoAdaptor::Unknown {
                keytag: keytag.clone(),
            })?
            .adaptor_key;
        let mut names = self.named_with_key(cache, &key);
        match names.len() {
            1 => Ok(names.remove(0)),
            0 => Err(NoAdaptor::Missing {
                keytag: keytag.clone(),
                key,
                unreachable: vec![],
            }),
            _ => Err(NoAdaptor::Several {
                keytag: keytag.clone(),
                key,
                names,
            }),
        }
    }

    /// The url of the adaptor serving `keytag`, by what's cached.
    pub fn url_of(&self, cache: &Cache, keytag: &Keytag) -> Option<String> {
        let name = self.adaptor_of(cache, keytag).ok()?;
        self.adaptors.get(&name).cloned()
    }

    /// Where the validator is deployed: as said, else as the adaptor at `url` (or any we've
    /// heard from) says.
    pub fn host_address(
        &self,
        cache: &Cache,
        url: Option<&str>,
    ) -> Result<Address<kind::Shelley>, l1::Error> {
        if let Some(address) = &self.host_address {
            return Ok(address.clone());
        }
        let cached = url
            .and_then(|url| cache.info(url))
            .or_else(|| cache.infos().next().map(|(_, c)| c))
            .ok_or(l1::Error::NoHostAddress)?;
        let address = cached.response.tx_help.host_address.as_str();
        Address::try_from(address).map_err(|e| l1::Error::HostAddress {
            address: address.to_string(),
            why: e.to_string(),
        })
    }

    /// The adaptor's name for a channel: by what's cached, else by `key`, its adaptor's key
    /// (a channel not yet on chain).
    fn adaptor_label(&self, cache: &Cache, keytag: &Keytag, key: Option<VerifyingKey>) -> String {
        let key = match (self.adaptor_of(cache, keytag), key) {
            (Ok(name), _) => return name,
            (Err(NoAdaptor::Missing { key, .. }), _) => key,
            (Err(NoAdaptor::Several { .. }), _) => return "ambiguous".to_string(),
            (Err(NoAdaptor::Unknown { .. }), Some(key)) => key,
            (Err(NoAdaptor::Unknown { .. }), None) => return "?".to_string(),
        };
        match self.named_with_key(cache, &key).as_slice() {
            [one] => one.clone(),
            [] => format!("unknown {}", &key.to_string()[..8]),
            _ => "ambiguous".to_string(),
        }
    }

    /// The channel `keytag`, as a person names it; `adaptor_key` for one not on chain yet.
    pub fn channel_ref(
        &self,
        cache: &Cache,
        keytag: &Keytag,
        adaptor_key: Option<VerifyingKey>,
    ) -> ChannelRef {
        let (key, tag) = keytag.split();
        ChannelRef {
            keytag: keytag.clone(),
            tag: view::tag_label(&tag),
            key: self.keyring.name(&key).unwrap_or("?").to_string(),
            adaptor: self.adaptor_label(cache, keytag, adaptor_key),
        }
    }

    /// A batch's steps and opens, as entries.
    pub fn entries(&self, cache: &Cache, batch: &Batch) -> Vec<Entry> {
        let steps = batch.wants().iter().filter_map(|(r, want)| match r {
            Ref::ByKeytag(keytag) => Some(Entry {
                channel: self.channel_ref(cache, keytag, None),
                step: Step::Want(want.clone()),
            }),
            Ref::ByInput(_) => None,
        });
        let opens = batch.opens().iter().map(|(keytag, channel)| Entry {
            channel: self.channel_ref(cache, keytag, Some(channel.constants().sub_vkey)),
            step: Step::Open {
                amount: channel.amount(),
            },
        });
        steps.chain(opens).collect()
    }

    /// What's saved: staged, and sent but not seen landing (as of the last look at the chain).
    pub fn queue_view(&self, state: &State) -> QueueView {
        QueueView {
            queued: self.entries(&state.cache, &state.queue.staged),
            in_flight: state
                .queue
                .in_flight
                .iter()
                .map(|(txid, batch)| Sent {
                    txid: txid.to_string(),
                    carried: self.entries(&state.cache, batch),
                })
                .collect(),
        }
    }
}
