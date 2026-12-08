//! Choosing what a command acts on: a key, an adaptor, a channel. Given by its selector, or,
//! without one, the only one there is; otherwise an error naming them. One place for every
//! command, so they choose alike.

use crate::args::ChannelSel;
use cardano_sdk::SigningKey;
use konduit_client::{
    cache::{Cache, Resolution},
    config::Config as AdaptorUrls,
    keyring::Keyring,
};
use konduit_core::{Keytag, Tag, VerifyingKey};
use serde::Serialize;
use std::collections::BTreeMap;

/// Why nothing, or not one thing, was chosen.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("no {what} `{name}`: {}", configured(names))]
    Unknown {
        what: &'static str,
        name: String,
        names: Vec<String>,
    },
    #[error("no {what} configured")]
    NoneConfigured { what: &'static str },
    #[error("several {what}s configured ({}): choose one with `--{flag}`", names.join(", "))]
    Several {
        what: &'static str,
        flag: &'static str,
        names: Vec<String>,
    },
    #[error("several {what}s configured ({}), and this command takes none", names.join(", "))]
    CantChoose {
        what: &'static str,
        names: Vec<String>,
    },
    /// No channel of ours matches (the chain may know better than the cache).
    #[error("no channel {wanted}{}", ours(known))]
    NoChannel { wanted: String, known: Vec<String> },
    #[error("several channels {wanted}: {}", known.join(", "))]
    SeveralChannels { wanted: String, known: Vec<String> },
    #[error(
        "channel {keytag} is with adaptor key {key}, which no named adaptor has{}",
        unreachable_list(unreachable)
    )]
    AdaptorMissing {
        keytag: String,
        key: String,
        unreachable: Vec<String>,
    },
    #[error("channel {keytag} is with adaptor key {key}, which several named adaptors have ({}): choose one with `select`", names.join(", "))]
    AdaptorAmbiguous {
        keytag: String,
        key: String,
        names: Vec<String>,
    },
}

fn configured(names: &[String]) -> String {
    if names.is_empty() {
        "none configured".to_string()
    } else {
        format!("configured are {}", names.join(", "))
    }
}

fn ours(known: &[String]) -> String {
    if known.is_empty() {
        ": none known for our keys".to_string()
    } else {
        format!(": ours are {}", known.join(", "))
    }
}

fn unreachable_list(names: &[String]) -> String {
    if names.is_empty() {
        String::new()
    } else {
        format!(" (unreachable: {})", names.join(", "))
    }
}

/// The entry of `items` named `given`, or, without one, the only entry. `flag` chooses among
/// several (none: the command can't).
pub fn named<'a, T>(
    items: &'a BTreeMap<String, T>,
    given: Option<&str>,
    what: &'static str,
    flag: Option<&'static str>,
) -> Result<(&'a String, &'a T), Error> {
    let names = || items.keys().cloned().collect::<Vec<_>>();
    if let Some(name) = given {
        return items.get_key_value(name).ok_or_else(|| Error::Unknown {
            what,
            name: name.to_string(),
            names: names(),
        });
    }
    let mut iter = items.iter();
    match (iter.next(), iter.next()) {
        (None, _) => Err(Error::NoneConfigured { what }),
        (Some(one), None) => Ok(one),
        (Some(_), Some(_)) => Err(match flag {
            Some(flag) => Error::Several {
                what,
                flag,
                names: names(),
            },
            None => Error::CantChoose {
                what,
                names: names(),
            },
        }),
    }
}

/// A channel of ours, as outputs name it: its keytag, its tag as `--tag` takes it, and its
/// key and adaptor by name. Text: `channel @demo (key consumer, adaptor gateway)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChannelRef {
    pub keytag: String,
    /// `@text` if printable, else hex.
    pub tag: String,
    pub key: String,
    /// A name, `unknown <key prefix>`, or `ambiguous`.
    pub adaptor: String,
}

impl std::fmt::Display for ChannelRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "channel {} (key {}, adaptor {})",
            self.tag, self.key, self.adaptor
        )
    }
}

/// One of our channels, as a choice is made among them.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub at: ChannelRef,
    pub keytag: Keytag,
    /// As the chain last showed it; `None` before it has.
    pub stage: Option<String>,
}

impl Candidate {
    /// Open, or not yet seen on chain (so, being opened).
    pub fn is_open(&self) -> bool {
        self.stage.as_deref().is_none_or(|s| s == "Opened")
    }

    fn tag(&self) -> Tag {
        self.keytag.split().1
    }

    fn describe(&self) -> String {
        format!(
            "{} (key {}, tag {}, adaptor {}, {})",
            self.at.keytag,
            self.at.key,
            self.at.tag,
            self.at.adaptor,
            self.stage.as_deref().unwrap_or("not yet on chain")
        )
    }
}

/// A tag's bytes as text, if they are printable UTF-8.
pub fn tag_text(tag: &[u8]) -> Option<&str> {
    std::str::from_utf8(tag)
        .ok()
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
}

/// A tag as `--tag` and `--channel tag:` take it: `@text` if printable, else hex.
pub fn tag_label(tag: &Tag) -> String {
    match tag_text(tag) {
        Some(text) => format!("@{text}"),
        None => tag.to_string(),
    }
}

fn list(candidates: &[&Candidate]) -> Vec<String> {
    candidates.iter().map(|c| c.describe()).collect()
}

/// The channel `given` names, among `candidates`: the one whose keytag starts with the
/// prefix, or whose tag is exactly the tag. Without `given`, the only open one.
pub fn channel(candidates: &[Candidate], given: Option<&ChannelSel>) -> Result<Keytag, Error> {
    let all: Vec<&Candidate> = candidates.iter().collect();
    let (wanted, matches): (String, Vec<&Candidate>) = match given {
        Some(ChannelSel::Tag(tag)) => (
            format!("has tag {}", tag_label(tag)),
            all.iter().copied().filter(|c| c.tag() == *tag).collect(),
        ),
        Some(ChannelSel::Prefix(prefix)) => (
            format!("starts with `{prefix}`"),
            all.iter()
                .copied()
                .filter(|c| c.keytag.to_hex().starts_with(prefix.as_str()))
                .collect(),
        ),
        None => (
            "is open".to_string(),
            all.iter().copied().filter(|c| c.is_open()).collect(),
        ),
    };
    match matches.as_slice() {
        [one] => Ok(one.keytag.clone()),
        [] => Err(Error::NoChannel {
            wanted,
            known: list(&all),
        }),
        many => Err(Error::SeveralChannels {
            wanted,
            known: list(many),
        }),
    }
}

/// The named keys and adaptors, to resolve selectors and name things in outputs.
pub struct Resolver {
    /// Signing keys, by name.
    pub keys: BTreeMap<String, SigningKey>,
    /// Adaptor urls (normalised), by name.
    pub adaptors: BTreeMap<String, String>,
}

impl Resolver {
    /// The signing key named, or the only one. `flag`: whether the command can choose.
    pub fn key(
        &self,
        given: Option<&str>,
        flag: Option<&'static str>,
    ) -> Result<(&String, &SigningKey), Error> {
        named(&self.keys, given, "signing key", flag)
    }

    /// The adaptor named, or the only one: its name and url.
    pub fn adaptor(&self, given: Option<&str>) -> Result<(&String, &String), Error> {
        named(&self.adaptors, given, "adaptor", Some("adaptor"))
    }

    /// A named adaptor, given by name or by its url: its name and url.
    pub fn adaptor_by(&self, name_or_url: &str) -> Result<(String, String), Error> {
        if let Some(url) = self.adaptors.get(name_or_url) {
            return Ok((name_or_url.to_string(), url.clone()));
        }
        let url = AdaptorUrls::normalize(name_or_url);
        match self.adaptor_name(&url) {
            Some(name) => Ok((name.to_string(), url)),
            None => Err(Error::Unknown {
                what: "adaptor",
                name: name_or_url.to_string(),
                names: self.adaptors.keys().cloned().collect(),
            }),
        }
    }

    /// The name an adaptor url is configured under.
    pub fn adaptor_name(&self, url: &str) -> Option<&str> {
        self.adaptors
            .iter()
            .find(|(_, u)| *u == url)
            .map(|(n, _)| n.as_str())
    }

    /// The name an adaptor url is configured under, else the url.
    pub fn adaptor_or_url<'a>(&'a self, url: &'a str) -> &'a str {
        self.adaptor_name(url).unwrap_or(url)
    }

    /// The name of one of our keys.
    pub fn key_name(&self, key: &VerifyingKey) -> Option<&str> {
        self.keys
            .iter()
            .find(|(_, k)| VerifyingKey::from(k.to_verification_key()) == *key)
            .map(|(n, _)| n.as_str())
    }

    /// How a channel's adaptor reads to a person: its name, else `unknown <key prefix>`.
    pub fn adaptor_label(&self, resolution: &Resolution, key: &VerifyingKey) -> String {
        match resolution {
            Resolution::Unique(url) | Resolution::Kept(url) => self.adaptor_or_url(url).to_string(),
            Resolution::Ambiguous(_) => "ambiguous".to_string(),
            Resolution::Missing => {
                format!(
                    "unknown {}",
                    key.to_string().chars().take(8).collect::<String>()
                )
            }
        }
    }

    /// The channel `keytag`, as outputs name it.
    pub fn channel_ref(&self, cache: &Cache, urls: &AdaptorUrls, keytag: &Keytag) -> ChannelRef {
        let (key, tag) = keytag.split();
        let adaptor = match cache.snapshot(keytag) {
            Some(snapshot) => {
                let resolution = cache.resolve(urls, keytag, &snapshot.adaptor_key);
                self.adaptor_label(&resolution, &snapshot.adaptor_key)
            }
            None => "?".to_string(),
        };
        ChannelRef {
            keytag: keytag.to_string(),
            tag: tag_label(&tag),
            key: self.key_name(&key).unwrap_or("?").to_string(),
            adaptor,
        }
    }

    /// The cached channels of our keys.
    pub fn candidates(
        &self,
        cache: &Cache,
        urls: &AdaptorUrls,
        keyring: &Keyring,
    ) -> Vec<Candidate> {
        cache
            .snapshots()
            .filter(|(keytag, _)| keyring.has(&keytag.split().0))
            .map(|(keytag, snapshot)| Candidate {
                at: self.channel_ref(cache, urls, keytag),
                keytag: keytag.clone(),
                stage: snapshot.l1.as_ref().map(|l1| l1.stage.label().to_string()),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(names: &[&str]) -> BTreeMap<String, u8> {
        names.iter().map(|n| (n.to_string(), 0)).collect()
    }

    fn err<T: std::fmt::Debug>(r: Result<T, Error>) -> String {
        r.unwrap_err().to_string()
    }

    #[test]
    fn a_name_omitted_means_the_only_one() {
        let one = map(&["alice"]);
        assert_eq!(named(&one, None, "key", Some("key")).unwrap().0, "alice");
    }

    #[test]
    fn a_name_omitted_among_several_is_an_error_listing_them() {
        let two = map(&["alice", "bob"]);
        let e = err(named(&two, None, "key", Some("key")));
        assert!(e.contains("alice, bob") && e.contains("--key"), "{e}");
        let e = err(named(&two, None, "key", None));
        assert!(e.contains("alice, bob") && e.contains("takes none"), "{e}");
    }

    #[test]
    fn none_configured_says_so() {
        let none = map(&[]);
        assert_eq!(
            err(named(&none, None, "adaptor", Some("adaptor"))),
            "no adaptor configured"
        );
        assert_eq!(
            err(named(&none, Some("x"), "adaptor", Some("adaptor"))),
            "no adaptor `x`: none configured"
        );
    }

    #[test]
    fn a_name_given_is_taken_or_refused_listing_them() {
        let two = map(&["gateway", "merchant"]);
        let got = named(&two, Some("merchant"), "adaptor", Some("adaptor"));
        assert_eq!(got.unwrap().0, "merchant");
        let e = err(named(&two, Some("gate"), "adaptor", Some("adaptor")));
        assert!(
            e.contains("`gate`") && e.contains("gateway, merchant"),
            "{e}"
        );
    }

    fn candidate(key: u8, tag: &[u8], stage: Option<&str>) -> Candidate {
        let vk = VerifyingKey::from([key; 32]);
        let tag = Tag::from(tag.to_vec());
        let keytag = Keytag::new(&vk, &tag);
        Candidate {
            at: ChannelRef {
                keytag: keytag.to_string(),
                tag: tag_label(&tag),
                key: format!("k{key}"),
                adaptor: "gateway".to_string(),
            },
            keytag,
            stage: stage.map(str::to_string),
        }
    }

    fn tag(t: &[u8]) -> ChannelSel {
        ChannelSel::Tag(Tag::from(t.to_vec()))
    }

    fn prefix(p: &str) -> ChannelSel {
        ChannelSel::Prefix(p.to_string())
    }

    #[test]
    fn a_channel_omitted_means_the_only_open_one() {
        let cs = [
            candidate(0xaa, b"a", Some("Closed")),
            candidate(0xbb, b"b", Some("Opened")),
        ];
        assert_eq!(channel(&cs, None).unwrap(), cs[1].keytag);
        // Not yet on chain counts as open: it is being opened.
        let cs = [candidate(0xaa, b"a", None)];
        assert_eq!(channel(&cs, None).unwrap(), cs[0].keytag);
    }

    #[test]
    fn a_channel_omitted_among_several_open_is_an_error_listing_them() {
        let cs = [
            candidate(0xaa, b"a", Some("Opened")),
            candidate(0xbb, b"b", None),
            candidate(0xcc, b"c", Some("Closed")),
        ];
        let e = channel(&cs, None).unwrap_err();
        assert!(matches!(e, Error::SeveralChannels { .. }));
        let e = e.to_string();
        assert!(
            e.contains(&cs[0].keytag.to_hex())
                && e.contains(&cs[1].keytag.to_hex())
                && !e.contains(&cs[2].keytag.to_hex()),
            "{e}"
        );
        // Each is named by key, tag and adaptor, not just the key.
        assert!(
            e.contains("key k170") && e.contains("tag @a") && e.contains("adaptor gateway"),
            "{e}"
        );
    }

    #[test]
    fn no_channel_or_none_open_is_an_error() {
        assert_eq!(
            channel(&[], None).unwrap_err().to_string(),
            "no channel is open: none known for our keys"
        );
        let cs = [candidate(0xaa, b"a", Some("Responded"))];
        let e = channel(&cs, None).unwrap_err();
        assert!(matches!(e, Error::NoChannel { .. }));
        assert!(e.to_string().contains(&cs[0].keytag.to_hex()), "{e}");
    }

    #[test]
    fn a_prefix_picks_any_of_ours_open_or_not() {
        let cs = [
            candidate(0xaa, b"a", Some("Opened")),
            candidate(0xab, b"b", Some("Closed")),
        ];
        assert_eq!(channel(&cs, Some(&prefix("ab"))).unwrap(), cs[1].keytag);
        assert_eq!(channel(&cs, Some(&prefix("aaaa"))).unwrap(), cs[0].keytag);
    }

    #[test]
    fn an_ambiguous_or_unmatched_prefix_is_an_error() {
        let cs = [
            candidate(0xaa, b"a", Some("Opened")),
            candidate(0xab, b"b", Some("Opened")),
        ];
        let e = channel(&cs, Some(&prefix("a"))).unwrap_err();
        assert!(matches!(e, Error::SeveralChannels { .. }));
        let e = channel(&cs, Some(&prefix("ff"))).unwrap_err();
        assert!(matches!(e, Error::NoChannel { .. }));
        assert!(e.to_string().contains(&cs[0].keytag.to_hex()), "{e}");
    }

    #[test]
    fn a_tag_picks_exactly_by_text_or_hex_open_or_not() {
        let cs = [
            candidate(0xaa, b"gw", Some("Opened")),
            candidate(0xaa, b"gateway-merchant", Some("Opened")),
            candidate(0xbb, b"smoke", Some("Responded")),
        ];
        assert_eq!(channel(&cs, Some(&tag(b"gw"))).unwrap(), cs[0].keytag);
        assert_eq!(
            channel(&cs, Some(&tag(b"gateway-merchant"))).unwrap(),
            cs[1].keytag
        );
        assert_eq!(channel(&cs, Some(&tag(b"smoke"))).unwrap(), cs[2].keytag);
    }

    #[test]
    fn a_tag_unmatched_or_shared_is_an_error() {
        let cs = [
            candidate(0xaa, b"demo", Some("Opened")),
            candidate(0xbb, b"demo", Some("Opened")),
            candidate(0xcc, b"other", Some("Opened")),
        ];
        let e = channel(&cs, Some(&tag(b"demo"))).unwrap_err();
        assert!(matches!(e, Error::SeveralChannels { .. }));
        let e = e.to_string();
        assert!(
            e.contains(&cs[0].keytag.to_hex())
                && e.contains(&cs[1].keytag.to_hex())
                && !e.contains(&cs[2].keytag.to_hex()),
            "{e}"
        );
        let e = channel(&cs, Some(&tag(b"nope"))).unwrap_err().to_string();
        assert!(
            e.starts_with("no channel has tag @nope: ours are") && e.contains("tag @other"),
            "{e}"
        );
    }

    #[test]
    fn a_tag_reads_as_text_only_when_printable() {
        assert_eq!(tag_label(&Tag::from(b"gw".to_vec())), "@gw");
        assert_eq!(tag_label(&Tag::from(vec![0xff, 0x00])), "ff00");
        assert_eq!(tag_label(&Tag::from(b"a\nb".to_vec())), "610a62");
        assert_eq!(tag_text(&[]), None);
    }
}
