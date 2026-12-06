//! What a consumer has learned and could learn again.
//!
//! Nothing here is a basis for a safety decision: an adaptor's terms are
//! asked of it afresh before anything irreversible, and the chain is the
//! authority on channels. What the cache saves is asking, and what it keeps
//! that couldn't be asked again is the user's choices (which adaptor serves
//! an ambiguous channel) and the activity logs, which are only for people to read.
//!
//! So a lost or damaged cache costs a refetch, and a platform should drop it
//! rather than refuse to start. It needs no journal either: it is plain data,
//! mutated directly, and a platform saves a snapshot of it
//! (`minicbor::to_vec(&cache)`) whenever suits: at the end of a run, say.

use crate::{
    config::Config,
    core::{Duration, Keytag, Lock},
};
use konduit_core::VerifyingKey;
use konduit_l2_dto::info;
use std::collections::BTreeMap;

/// An adaptor's `/info`, and when we asked.
#[derive(Debug, Clone, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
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

/// A channel the chain showed us, and which adaptor serves it.
#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct ChannelEntry {
    /// The key of the adaptor the channel is with, as the chain says (its `sub_vkey`).
    #[n(0)]
    pub adaptor_key: VerifyingKey,
    #[n(1)]
    pub stage: String,
    #[n(2)]
    pub amount: u64,
    #[n(3)]
    pub seen_at: Duration,
    /// The url of the adaptor chosen to serve it, if one has been.
    #[n(4)]
    pub adaptor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub enum L1Event {
    /// We submitted a transaction.
    #[n(0)]
    Submitted {
        #[n(0)]
        kind: String,
        #[n(1)]
        tx: String,
    },
    /// A scan showed a channel in a new stage, or with a new amount.
    #[n(1)]
    Observed {
        #[n(0)]
        keytag: Keytag,
        #[n(1)]
        stage: String,
        #[n(2)]
        amount: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub enum L2Event {
    #[n(0)]
    Info {
        #[n(0)]
        url: String,
    },
    #[n(1)]
    Quote {
        #[n(0)]
        keytag: Keytag,
        #[n(1)]
        rail: String,
        #[n(2)]
        amount: u64,
        #[n(3)]
        fee: u64,
    },
    /// We signed a cheque, and handed it over.
    #[n(2)]
    Commit {
        #[n(0)]
        keytag: Keytag,
        #[n(1)]
        rail: String,
        #[n(2)]
        lock: Lock,
        #[n(3)]
        amount: u64,
    },
    #[n(3)]
    Squash {
        #[n(0)]
        keytag: Keytag,
        #[n(1)]
        squashed: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct L1Entry {
    #[n(0)]
    pub at: Duration,
    #[n(1)]
    pub event: L1Event,
}

#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct L2Entry {
    #[n(0)]
    pub at: Duration,
    #[n(1)]
    pub event: L2Event,
}

#[derive(Debug, Clone, Default, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Cache {
    /// By adaptor url.
    #[n(0)]
    infos: BTreeMap<String, Info>,
    #[n(1)]
    channels: BTreeMap<Keytag, ChannelEntry>,
    #[n(2)]
    l1: Vec<L1Entry>,
    #[n(3)]
    l2: Vec<L2Entry>,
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

    pub fn channel(&self, keytag: &Keytag) -> Option<&ChannelEntry> {
        self.channels.get(keytag)
    }

    pub fn channels(&self) -> impl Iterator<Item = (&Keytag, &ChannelEntry)> {
        self.channels.iter()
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
            .channel(keytag)
            .and_then(|entry| entry.adaptor.as_deref())
            .filter(|url| config.contains(url));
        resolve(self.providers(config, key), previous)
    }

    pub fn l1_log(&self) -> &[L1Entry] {
        &self.l1
    }

    pub fn l2_log(&self) -> &[L2Entry] {
        &self.l2
    }

    pub fn insert_info(&mut self, url: &str, info: Info) {
        self.infos.insert(Config::normalize(url), info);
    }

    pub fn insert_channel(&mut self, keytag: Keytag, entry: ChannelEntry) {
        self.channels.insert(keytag, entry);
    }

    /// The channel is gone from the chain.
    pub fn remove_channel(&mut self, keytag: &Keytag) {
        self.channels.remove(keytag);
    }

    /// The adaptor at `url` is no longer known: forget its info, and any choice of it.
    pub fn forget(&mut self, url: &str) {
        let url = Config::normalize(url);
        self.infos.remove(&url);
        for entry in self.channels.values_mut() {
            if entry.adaptor.as_deref() == Some(url.as_str()) {
                entry.adaptor = None;
            }
        }
    }

    pub fn push_l1(&mut self, entry: L1Entry) {
        self.l1.push(entry);
    }

    pub fn push_l2(&mut self, entry: L2Entry) {
        self.l2.push(entry);
    }

    /// Drops log entries older than `before`; returns how many went.
    pub fn gc(&mut self, before: Duration) -> usize {
        let was = self.l1.len() + self.l2.len();
        self.l1.retain(|e| e.at >= before);
        self.l2.retain(|e| e.at >= before);
        was - self.l1.len() - self.l2.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn entry(adaptor_key: u8, adaptor: Option<&str>) -> ChannelEntry {
        ChannelEntry {
            adaptor_key: key(adaptor_key),
            stage: "opened".into(),
            amount: 5,
            seen_at: Duration::from_millis(1),
            adaptor: adaptor.map(str::to_string),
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
        cache.insert_channel(keytag(1), entry(7, Some("http://b")));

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
        cache.insert_channel(keytag(1), entry(7, Some("http://c")));
        assert!(matches!(
            cache.resolve(&config(&["http://a", "http://b"]), &keytag(1), &key(7)),
            Resolution::Ambiguous(_)
        ));
    }

    #[test]
    fn forgetting_an_adaptor_clears_its_info_and_choices() {
        let mut cache = Cache::default();
        cache.insert_info("http://a", info_of(7));
        cache.insert_channel(keytag(1), entry(7, Some("http://a")));
        cache.forget("http://a/");
        assert!(cache.info("http://a").is_none());
        assert_eq!(cache.channel(&keytag(1)).unwrap().adaptor, None);
    }

    #[test]
    fn gc_drops_only_old_log_entries_and_counts_them() {
        let mut cache = Cache::default();
        for at in [1, 5, 9] {
            cache.push_l1(L1Entry {
                at: Duration::from_millis(at),
                event: L1Event::Submitted {
                    kind: "open".into(),
                    tx: "t".into(),
                },
            });
            cache.push_l2(L2Entry {
                at: Duration::from_millis(at),
                event: L2Event::Info { url: "u".into() },
            });
        }
        assert_eq!(cache.gc(Duration::from_millis(6)), 4);
        assert_eq!(cache.l1_log().len(), 1);
        assert_eq!(cache.l2_log().len(), 1);
        assert_eq!(cache.gc(Duration::from_millis(6)), 0);
    }

    #[test]
    fn a_cache_round_trips_through_cbor() {
        let mut cache = Cache::default();
        cache.insert_info("http://a", info_of(7));
        cache.insert_channel(keytag(1), entry(7, Some("http://a")));
        cache.push_l2(L2Entry {
            at: Duration::from_millis(3),
            event: L2Event::Commit {
                keytag: keytag(1),
                rail: "konduit".into(),
                lock: Lock([2; 32]),
                amount: 9,
            },
        });
        let bytes = minicbor::to_vec(&cache).unwrap();
        let back: Cache = minicbor::decode(&bytes).unwrap();
        assert_eq!(minicbor::to_vec(&back).unwrap(), bytes);
        assert_eq!(back.info("http://a").unwrap().adaptor_key(), key(7));
    }
}
