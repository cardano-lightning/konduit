//! What a consumer has learned and could learn again.
//!
//! Nothing here is a basis for a safety decision: an adaptor's terms are asked of it afresh
//! before anything irreversible, and the chain is the authority on channels. So a lost or
//! damaged cache costs a refetch, and a platform drops it rather than refuse to start. It is
//! plain data, mutated directly, and saved whenever suits. Activity logs are not here: they
//! are the [`History`](crate::history::History).
//!
//! It holds adaptor infos (by url), and one [`Snapshot`] per channel, overwritten in place.
//! Which adaptor serves a channel is not kept: it is the named adaptor whose info has the
//! channel's key ([`crate::config::Config::adaptor_of`]).

use crate::core::{Duration, Input, Keytag, SquashBody};
use konduit_core::{Stage, VerifyingKey};
use konduit_l2_dto::info;
use std::collections::BTreeMap;

/// An adaptor's `/info`, and when we asked.
#[derive(Debug, Clone, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Info {
    #[n(0)]
    pub fetched_at: Duration,
    #[n(1)]
    pub response: info::Response,
}

impl Info {
    pub fn adaptor_key(&self) -> VerifyingKey {
        self.response.channel_parameters.adaptor_key
    }
}

/// A channel as the chain last showed it.
#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct L1Snapshot {
    /// As the datum has it, deadlines and all.
    #[n(0)]
    pub stage: Stage,
    #[n(1)]
    pub amount: u64,
    /// The utxo the channel is in.
    #[n(2)]
    pub out_ref: Input,
    #[n(3)]
    pub seen_at: Duration,
}

/// A channel as its adaptor last showed it.
#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct L2Snapshot {
    /// The latest squash we know we signed.
    #[n(0)]
    pub squash: SquashBody,
    /// Cheques out beyond the squash: locked ones the adaptor holds, unlocked ones not yet
    /// squashed, and ones we committed since.
    #[n(1)]
    pub held: u64,
    #[n(2)]
    pub seen_at: Duration,
}

/// What we know of one channel, overwritten in place: its adaptor's key (the chain's
/// `sub_vkey`), and how it stands on L1 and on L2.
#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Snapshot {
    #[n(0)]
    pub adaptor_key: VerifyingKey,
    #[n(2)]
    pub l1: L1Snapshot,
    /// Not until a squash exchange with its adaptor.
    #[n(3)]
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub l2: Option<L2Snapshot>,
}

impl Snapshot {
    /// What an open channel has left to pay with: its amount on chain, less what the adaptor
    /// is owed beyond what it has already subbed (the squash less the datum's `subbed`), less
    /// the cheques held beyond the squash. Only once the adaptor has been seen too,
    /// and only while open: once closed, nothing more can be paid.
    pub fn spendable(&self) -> Option<u64> {
        let (l1, l2) = (&self.l1, self.l2.as_ref()?);
        let Stage::Opened(subbed, _) = &l1.stage else {
            return None;
        };
        let owed = l2.squash.amount().saturating_sub(*subbed);
        Some(l1.amount.saturating_sub(owed).saturating_sub(l2.held))
    }
}

#[derive(Debug, Clone, Default, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Cache {
    /// By adaptor url.
    #[n(0)]
    infos: BTreeMap<String, Info>,
    #[n(1)]
    snapshots: BTreeMap<Keytag, Snapshot>,
}

impl Cache {
    pub fn info(&self, url: &str) -> Option<&Info> {
        self.infos.get(url)
    }

    pub fn infos(&self) -> impl Iterator<Item = (&String, &Info)> {
        self.infos.iter()
    }

    pub fn snapshot(&self, keytag: &Keytag) -> Option<&Snapshot> {
        self.snapshots.get(keytag)
    }

    pub fn snapshot_mut(&mut self, keytag: &Keytag) -> Option<&mut Snapshot> {
        self.snapshots.get_mut(keytag)
    }

    pub fn snapshots(&self) -> impl Iterator<Item = (&Keytag, &Snapshot)> {
        self.snapshots.iter()
    }

    pub fn insert_info(&mut self, url: &str, info: Info) {
        self.infos.insert(url.to_string(), info);
    }

    pub fn insert_snapshot(&mut self, keytag: Keytag, snapshot: Snapshot) {
        self.snapshots.insert(keytag, snapshot);
    }

    /// The channel is gone from the chain.
    pub fn remove_snapshot(&mut self, keytag: &Keytag) {
        self.snapshots.remove(keytag);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Hash;
    use konduit_l2_dto::{AdaptorChannelParameters, info::TosInfo, info::TxHelp};

    fn key(n: u8) -> VerifyingKey {
        VerifyingKey::from([n; 32])
    }
    fn keytag(n: u8) -> Keytag {
        Keytag::try_from([vec![1u8; 32], vec![n]].concat()).unwrap()
    }
    fn info_of(adaptor: u8) -> Info {
        Info {
            fetched_at: Duration::from_millis(1),
            response: info::Response {
                tos: TosInfo {
                    flat_fee: 1,
                    time_margin: Duration::from_millis(2),
                    rails: vec!["konduit".into()],
                },
                channel_parameters: AdaptorChannelParameters {
                    adaptor_key: key(adaptor),
                    close_period: Duration::from_millis(3),
                    tag_length: 4,
                },
                tx_help: TxHelp {
                    host_address: "addr_test1qz7n46v3kk40ejh7tjnswk9ax65m97rj74lk6wsllg8twaaa8t5erdd2ln90uh98qavt6d4fktu89atld5apl7swkamsgzr6uc".into(),
                    validator: [0; 28],
                },
            },
        }
    }
    fn snapshot(adaptor_key: u8) -> Snapshot {
        Snapshot {
            l1: L1Snapshot {
                stage: Stage::Opened(0, vec![]),
                amount: 5,
                out_ref: Input::new(Hash::from([3; 32]), 1),
                seen_at: Duration::from_millis(1),
            },
            adaptor_key: key(adaptor_key),
            l2: None,
        }
    }

    #[test]
    fn spendable_needs_both_layers_counts_subbed_and_only_while_open() {
        let mut s = snapshot(7);
        assert_eq!(s.spendable(), None);
        s.l2 = Some(L2Snapshot {
            squash: SquashBody::new(2, 1, Default::default()).unwrap(),
            held: 1,
            seen_at: Duration::from_millis(2),
        });
        assert_eq!(s.spendable(), Some(2));
        s.l2.as_mut().unwrap().held = 9;
        assert_eq!(s.spendable(), Some(0));
        // 1 of the squash already subbed (and gone from the amount): only 1 more is owed.
        s.l2.as_mut().unwrap().held = 1;
        s.l1.stage = Stage::Opened(1, vec![]);
        assert_eq!(s.spendable(), Some(3));
        // Closed: nothing more to pay with.
        s.l1.stage = Stage::Closed(0, vec![], Duration::from_millis(9));
        assert_eq!(s.spendable(), None);
    }

    #[test]
    fn a_cache_round_trips_through_cbor() {
        let mut cache = Cache::default();
        cache.insert_info("http://a", info_of(7));
        let mut s = snapshot(7);
        s.l2 = Some(L2Snapshot {
            squash: SquashBody::new(2, 1, Default::default()).unwrap(),
            held: 1,
            seen_at: Duration::from_millis(2),
        });
        cache.insert_snapshot(keytag(1), s.clone());
        let bytes = minicbor::to_vec(&cache).unwrap();
        let back: Cache = minicbor::decode(&bytes).unwrap();
        assert_eq!(minicbor::to_vec(&back).unwrap(), bytes);
        assert_eq!(back.info("http://a").unwrap().adaptor_key(), key(7));
        assert_eq!(back.snapshot(&keytag(1)), Some(&s));
    }

    /// Adaptor infos, a snapshot with both layers, and one without L2.
    #[cfg(feature = "serde")]
    fn full_and_bare() -> Cache {
        let mut cache = Cache::default();
        cache.insert_info("http://a", info_of(7));
        cache.insert_info("http://b", info_of(8));
        let mut s = snapshot(7);
        s.l2 = Some(L2Snapshot {
            squash: SquashBody::new(2, 1, Default::default()).unwrap(),
            held: 1,
            seen_at: Duration::from_millis(2),
        });
        cache.insert_snapshot(keytag(1), s);
        cache.insert_snapshot(keytag(2), snapshot(8));
        cache
    }

    /// The same cache, as far as its CBOR goes (`Info` has no `PartialEq`).
    #[cfg(feature = "serde")]
    fn assert_same(back: &Cache, cache: &Cache) {
        assert_eq!(
            minicbor::to_vec(back).unwrap(),
            minicbor::to_vec(cache).unwrap()
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_cache_round_trips_through_json() {
        let cache = full_and_bare();
        let json = serde_json::to_string(&cache).unwrap();
        assert_same(&serde_json::from_str(&json).unwrap(), &cache);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_cache_round_trips_through_toml() {
        let cache = full_and_bare();
        // TOML has no null: a `None` must be left out, or this fails.
        let text = toml::to_string(&cache).unwrap();
        assert_same(&toml::from_str(&text).unwrap(), &cache);

        let empty = Cache::default();
        let text = toml::to_string(&empty).unwrap();
        assert_same(&toml::from_str(&text).unwrap(), &empty);
    }
}
