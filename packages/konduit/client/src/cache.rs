//! What a consumer has learned and could learn again.
//!
//! Nothing here is a basis for a safety decision: an adaptor's terms are
//! asked of it afresh before anything irreversible, and the chain is the
//! authority on channels. What the cache saves is asking, and what it keeps
//! that couldn't be asked again is the user's choices (which adaptor serves
//! an ambiguous channel). Activity logs are not here: they are the
//! [`History`](crate::history::History).
//!
//! It holds adaptor infos, and one [`Snapshot`] per channel, overwritten in place.
//!
//! So a lost or damaged cache costs a refetch, and a platform should drop it
//! rather than refuse to start. It needs no journal either: it is plain data,
//! mutated directly, and a platform saves a copy of it
//! (`minicbor::to_vec(&cache)`) whenever suits: at the end of a run, say.

use crate::{
    config::Config,
    core::{Duration, Input, Keytag, SquashBody},
};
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

/// What we know of one channel, overwritten in place: which adaptor serves it, and how it
/// stands on L1 and on L2.
#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Snapshot {
    /// The key of the adaptor the channel is with, as the chain says (its `sub_vkey`), or,
    /// before the chain shows it, as the chosen adaptor says.
    #[n(0)]
    pub adaptor_key: VerifyingKey,
    /// The url of the adaptor chosen to serve it, if one has been.
    #[n(1)]
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub adaptor: Option<String>,
    /// Not until a scan of the chain shows it.
    #[n(2)]
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub l1: Option<L1Snapshot>,
    /// Not until a squash exchange with its adaptor.
    #[n(3)]
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub l2: Option<L2Snapshot>,
}

impl Snapshot {
    /// A channel known only by its adaptor's key: neither chain nor adaptor has shown it yet.
    pub fn new(adaptor_key: VerifyingKey) -> Self {
        Self {
            adaptor_key,
            adaptor: None,
            l1: None,
            l2: None,
        }
    }

    /// What an open channel has left to pay with: its amount on chain, less what the adaptor
    /// is owed beyond what it has already subbed (the squash less the datum's `subbed`), less
    /// the cheques held beyond the squash. Only once both chain and adaptor have been seen,
    /// and only while open: once closed, nothing more can be paid.
    pub fn spendable(&self) -> Option<u64> {
        let (l1, l2) = (self.l1.as_ref()?, self.l2.as_ref()?);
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

/// Which adaptor serves a channel, once the known adaptors with its key are counted.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub enum Resolution {
    /// Exactly one known adaptor has the channel's key.
    Unique(String),
    /// Several do, and the earlier choice is still among them.
    Kept(String),
    /// Several do, and there is no earlier choice to go by: the user must select.
    Ambiguous(Vec<String>),
    /// None do: the adaptor's url isn't known.
    Missing,
}

impl Resolution {
    pub fn adaptor(&self) -> Option<&str> {
        match self {
            Self::Unique(url) | Self::Kept(url) => Some(url),
            Self::Ambiguous(_) | Self::Missing => None,
        }
    }
}

/// Picks among `candidates` (the known adaptors with a channel's key), going by
/// the `previous` choice where there is more than one.
pub fn resolve(candidates: Vec<String>, previous: Option<&str>) -> Resolution {
    match candidates.len() {
        0 => Resolution::Missing,
        1 => Resolution::Unique(candidates.into_iter().next().expect("one candidate")),
        _ => match previous.filter(|p| candidates.iter().any(|c| c == p)) {
            Some(p) => Resolution::Kept(p.to_string()),
            None => Resolution::Ambiguous(candidates),
        },
    }
}

impl Cache {
    pub fn info(&self, url: &str) -> Option<&Info> {
        self.infos.get(&Config::normalize(url))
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

    /// The known adaptors (in `config`) whose cached info has this key.
    pub fn providers(&self, config: &Config, key: &VerifyingKey) -> Vec<String> {
        config
            .urls()
            .iter()
            .filter(|url| self.info(url).is_some_and(|i| i.adaptor_key() == *key))
            .cloned()
            .collect()
    }

    /// Which adaptor serves the channel `keytag`, whose chain key is `key`.
    ///
    /// An earlier choice counts only while its url is still known to `config`: a
    /// choice of an adaptor that has been removed is no choice at all.
    pub fn resolve(&self, config: &Config, keytag: &Keytag, key: &VerifyingKey) -> Resolution {
        let previous = self
            .snapshot(keytag)
            .and_then(|snapshot| snapshot.adaptor.as_deref())
            .filter(|url| config.contains(url));
        resolve(self.providers(config, key), previous)
    }

    pub fn insert_info(&mut self, url: &str, info: Info) {
        self.infos.insert(Config::normalize(url), info);
    }

    pub fn insert_snapshot(&mut self, keytag: Keytag, snapshot: Snapshot) {
        self.snapshots.insert(keytag, snapshot);
    }

    /// The channel is gone from the chain.
    pub fn remove_snapshot(&mut self, keytag: &Keytag) {
        self.snapshots.remove(keytag);
    }

    /// The adaptor at `url` is no longer known: forget its info, and any choice of it.
    pub fn forget(&mut self, url: &str) {
        let url = Config::normalize(url);
        self.infos.remove(&url);
        for snapshot in self.snapshots.values_mut() {
            if snapshot.adaptor.as_deref() == Some(url.as_str()) {
                snapshot.adaptor = None;
            }
        }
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
    fn snapshot(adaptor_key: u8, adaptor: Option<&str>) -> Snapshot {
        Snapshot {
            adaptor: adaptor.map(str::to_string),
            l1: Some(L1Snapshot {
                stage: Stage::Opened(0, vec![]),
                amount: 5,
                out_ref: Input::new(Hash::from([3; 32]), 1),
                seen_at: Duration::from_millis(1),
            }),
            ..Snapshot::new(key(adaptor_key))
        }
    }
    fn config(urls: &[&str]) -> Config {
        let mut config = Config::default();
        for url in urls {
            config.add(url);
        }
        config
    }
    fn urls(urls: &[&str]) -> Vec<String> {
        urls.iter().map(|u| u.to_string()).collect()
    }

    #[test]
    fn resolution_covers_none_one_and_many() {
        assert_eq!(resolve(vec![], None), Resolution::Missing);
        assert_eq!(resolve(vec![], Some("a")), Resolution::Missing);
        // One candidate wins even over a different earlier choice.
        assert_eq!(
            resolve(urls(&["b"]), Some("a")),
            Resolution::Unique("b".into())
        );
        // Several, and no earlier choice (or one that's gone): the user must say.
        assert_eq!(
            resolve(urls(&["a", "b"]), None),
            Resolution::Ambiguous(urls(&["a", "b"]))
        );
        assert_eq!(
            resolve(urls(&["a", "b"]), Some("c")),
            Resolution::Ambiguous(urls(&["a", "b"]))
        );
        // Several, and the earlier choice is still one of them: keep it.
        assert_eq!(
            resolve(urls(&["a", "b"]), Some("b")),
            Resolution::Kept("b".into())
        );
        assert_eq!(resolve(urls(&["a", "b"]), Some("b")).adaptor(), Some("b"));
        assert_eq!(resolve(urls(&["a", "b"]), None).adaptor(), None);
    }

    #[test]
    fn providers_are_the_known_urls_with_the_key() {
        let config = config(&["http://a", "http://b", "http://c", "http://d"]);
        let mut cache = Cache::default();
        for (url, adaptor) in [("http://a", 7), ("http://b", 7), ("http://c", 8)] {
            cache.insert_info(url, info_of(adaptor));
        }
        // `d` has no cached info, so it can't be told apart yet.
        assert_eq!(
            cache.providers(&config, &key(7)),
            urls(&["http://a", "http://b"])
        );
        assert_eq!(cache.providers(&config, &key(8)), urls(&["http://c"]));
        assert!(cache.providers(&config, &key(9)).is_empty());
    }

    #[test]
    fn an_earlier_choice_of_an_unknown_url_is_no_choice() {
        let mut cache = Cache::default();
        cache.insert_info("http://a", info_of(7));
        cache.insert_info("http://b", info_of(7));
        cache.insert_snapshot(keytag(1), snapshot(7, Some("http://b")));

        // Both known, and the choice stands.
        let both = config(&["http://a", "http://b"]);
        assert_eq!(
            cache.resolve(&both, &keytag(1), &key(7)),
            Resolution::Kept("http://b".into())
        );

        // `b` no longer known, though its info and the choice linger: `a` is the only
        // provider, so it is taken, and the stale choice never counted.
        let only_a = config(&["http://a"]);
        assert_eq!(
            cache.resolve(&only_a, &keytag(1), &key(7)),
            Resolution::Unique("http://a".into())
        );

        // With two providers left and the choice among the removed, the user must say.
        let mut cache = Cache::default();
        for url in ["http://a", "http://b", "http://c"] {
            cache.insert_info(url, info_of(7));
        }
        cache.insert_snapshot(keytag(1), snapshot(7, Some("http://c")));
        assert!(matches!(
            cache.resolve(&config(&["http://a", "http://b"]), &keytag(1), &key(7)),
            Resolution::Ambiguous(_)
        ));
    }

    #[test]
    fn forgetting_an_adaptor_clears_its_info_and_choices() {
        let mut cache = Cache::default();
        cache.insert_info("http://a", info_of(7));
        cache.insert_snapshot(keytag(1), snapshot(7, Some("http://a")));
        cache.forget("http://a/");
        assert!(cache.info("http://a").is_none());
        assert_eq!(cache.snapshot(&keytag(1)).unwrap().adaptor, None);
    }

    #[test]
    fn spendable_needs_both_layers_counts_subbed_and_only_while_open() {
        let mut s = snapshot(7, None);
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
        s.l1.as_mut().unwrap().stage = Stage::Opened(1, vec![]);
        assert_eq!(s.spendable(), Some(3));
        // Closed: nothing more to pay with.
        s.l1.as_mut().unwrap().stage = Stage::Closed(0, vec![], Duration::from_millis(9));
        assert_eq!(s.spendable(), None);
        s.l1 = None;
        assert_eq!(s.spendable(), None);
    }

    #[test]
    fn a_cache_round_trips_through_cbor() {
        let mut cache = Cache::default();
        cache.insert_info("http://a", info_of(7));
        let mut s = snapshot(7, Some("http://a"));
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

    /// Adaptor infos, a snapshot with both layers, and one with neither (all `None`).
    #[cfg(feature = "serde")]
    fn full_and_bare() -> Cache {
        let mut cache = Cache::default();
        cache.insert_info("http://a", info_of(7));
        cache.insert_info("http://b", info_of(8));
        let mut s = snapshot(7, Some("http://a"));
        s.l2 = Some(L2Snapshot {
            squash: SquashBody::new(2, 1, Default::default()).unwrap(),
            held: 1,
            seen_at: Duration::from_millis(2),
        });
        cache.insert_snapshot(keytag(1), s);
        cache.insert_snapshot(keytag(2), Snapshot::new(key(8)));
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
        assert_eq!(text.matches("adaptor = ").count(), 1, "{text}");
        assert_same(&toml::from_str(&text).unwrap(), &cache);

        let empty = Cache::default();
        let text = toml::to_string(&empty).unwrap();
        assert_same(&toml::from_str(&text).unwrap(), &empty);
    }
}
