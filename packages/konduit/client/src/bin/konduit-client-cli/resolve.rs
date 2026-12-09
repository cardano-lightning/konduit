//! Choosing what a command acts on: a key, an adaptor, a channel. Given by its selector, or,
//! without one, the only one there is; otherwise an error naming them. One place for every
//! command, so they choose alike.

use crate::args::ChannelSel;
use cardano_sdk::SigningKey;
use konduit_core::{Keytag, Tag, VerifyingKey};
use serde::Serialize;
use std::collections::BTreeMap;

/// Why nothing, or not one thing, was chosen.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("no {what} `{name}`: {}", if names.is_empty() { "none configured".to_string() } else { format!("configured are {}", names.join(", ")) })]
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
    #[error("no channel {wanted}: {}", if known.is_empty() { "none known for our keys".to_string() } else { format!("ours are {}", known.join(", ")) })]
    NoChannel { wanted: String, known: Vec<String> },
    #[error("several channels {wanted}: {}", known.join(", "))]
    SeveralChannels { wanted: String, known: Vec<String> },
}

/// The entry of `items` named `given`, or, without one, the only entry; `flag` chooses among
/// several.
pub fn named<'a, T>(
    items: &'a BTreeMap<String, T>,
    given: Option<&str>,
    what: &'static str,
    flag: &'static str,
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
        (Some(_), Some(_)) => Err(Error::Several {
            what,
            flag,
            names: names(),
        }),
    }
}

/// A channel of ours, as outputs name it: its keytag, its tag as `--tag` takes it, and its
/// key and adaptor by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChannelRef {
    pub keytag: String,
    /// `@text` if printable, else hex.
    pub tag: String,
    pub key: String,
    /// A name, `unknown <key prefix>`, `ambiguous`, or `?` (not known yet).
    pub adaptor: String,
}

/// One of our channels, as a choice is made among them.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub at: ChannelRef,
    pub keytag: Keytag,
    /// As the chain last showed it.
    pub stage: String,
}

/// A tag as `--tag` and `--channel` take it: `@text` if printable UTF-8, else hex.
pub fn tag_label(tag: &Tag) -> String {
    match std::str::from_utf8(tag.as_ref()) {
        Ok(s) if !s.is_empty() && !s.chars().any(char::is_control) => format!("@{s}"),
        _ => tag.to_string(),
    }
}

/// The channel `given` names among `candidates` (its tag, or its keytag), open or not.
/// Without `given`, the only open one.
pub fn channel(candidates: &[Candidate], given: Option<&ChannelSel>) -> Result<Keytag, Error> {
    let describe = |c: &&Candidate| {
        format!(
            "{} (key {}, tag {}, adaptor {}, {})",
            c.at.keytag, c.at.key, c.at.tag, c.at.adaptor, c.stage
        )
    };
    let (wanted, matches): (String, Vec<&Candidate>) = match given {
        Some(sel) => (
            format!("is {}", tag_label(&Tag::from(sel.0.clone()))),
            candidates
                .iter()
                .filter(|c| sel.matches(&c.keytag))
                .collect(),
        ),
        None => (
            "is open".to_string(),
            candidates.iter().filter(|c| c.stage == "Opened").collect(),
        ),
    };
    match matches.as_slice() {
        [one] => Ok(one.keytag.clone()),
        [] => Err(Error::NoChannel {
            wanted,
            known: candidates.iter().map(|c| describe(&c)).collect(),
        }),
        many => Err(Error::SeveralChannels {
            wanted,
            known: many.iter().map(describe).collect(),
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
    /// The signing key named, or the only one.
    pub fn key(&self, given: Option<&str>) -> Result<(&String, &SigningKey), Error> {
        named(&self.keys, given, "signing key", "key")
    }

    /// The adaptor named, or the only one: its name and url.
    pub fn adaptor(&self, given: Option<&str>) -> Result<(&String, &String), Error> {
        named(&self.adaptors, given, "adaptor", "adaptor")
    }

    /// The name an adaptor url is configured under, else the url.
    pub fn adaptor_or_url<'a>(&'a self, url: &'a str) -> &'a str {
        self.adaptors
            .iter()
            .find(|(_, u)| *u == url)
            .map_or(url, |(n, _)| n.as_str())
    }

    /// The name of one of our keys.
    pub fn key_name(&self, key: &VerifyingKey) -> Option<&str> {
        self.keys
            .iter()
            .find(|(_, k)| VerifyingKey::from(k.to_verification_key()) == *key)
            .map(|(n, _)| n.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(names: &[&str]) -> BTreeMap<String, u8> {
        names.iter().map(|n| (n.to_string(), 0)).collect()
    }

    #[test]
    fn a_name_is_the_one_given_or_the_only_one() {
        let err = |r: Result<(&String, &u8), Error>| r.unwrap_err().to_string();
        assert_eq!(named(&map(&["a"]), None, "key", "key").unwrap().0, "a");
        let two = map(&["gateway", "merchant"]);
        assert_eq!(
            named(&two, Some("merchant"), "adaptor", "adaptor")
                .unwrap()
                .0,
            "merchant"
        );
        let e = err(named(&two, None, "key", "key"));
        assert!(
            e.contains("gateway, merchant") && e.contains("--key"),
            "{e}"
        );
        let e = err(named(&two, Some("gate"), "adaptor", "adaptor"));
        assert!(
            e.contains("`gate`") && e.contains("gateway, merchant"),
            "{e}"
        );
        assert_eq!(
            err(named(&map(&[]), None, "adaptor", "adaptor")),
            "no adaptor configured"
        );
    }

    fn candidate(key: u8, tag: &[u8], stage: &str) -> Candidate {
        let tag = Tag::from(tag.to_vec());
        let keytag = Keytag::new(&VerifyingKey::from([key; 32]), &tag);
        Candidate {
            at: ChannelRef {
                keytag: keytag.to_string(),
                tag: tag_label(&tag),
                key: format!("k{key}"),
                adaptor: "gateway".to_string(),
            },
            keytag,
            stage: stage.to_string(),
        }
    }

    fn sel(bytes: &[u8]) -> ChannelSel {
        ChannelSel(bytes.to_vec())
    }

    #[test]
    fn without_a_selector_the_only_open_channel() {
        let cs = [
            candidate(0xaa, b"a", "Closed"),
            candidate(0xbb, b"b", "Opened"),
        ];
        assert_eq!(channel(&cs, None).unwrap(), cs[1].keytag);
        let cs = [
            candidate(0xaa, b"a", "Opened"),
            candidate(0xbb, b"b", "Opened"),
        ];
        let e = channel(&cs, None).unwrap_err().to_string();
        assert!(
            e.contains("key k170") && e.contains("tag @a") && e.contains("tag @b"),
            "{e}"
        );
        assert_eq!(
            channel(&[], None).unwrap_err().to_string(),
            "no channel is open: none known for our keys"
        );
    }

    #[test]
    fn a_selector_is_a_tag_or_a_whole_keytag_open_or_not() {
        let cs = [
            candidate(0xaa, b"demo", "Opened"),
            candidate(0xbb, b"demo", "Opened"),
            candidate(0xcc, b"smoke", "Responded"),
        ];
        assert_eq!(channel(&cs, Some(&sel(b"smoke"))).unwrap(), cs[2].keytag);
        assert_eq!(
            channel(&cs, Some(&sel(cs[1].keytag.as_ref()))).unwrap(),
            cs[1].keytag
        );
        let e = channel(&cs, Some(&sel(b"demo"))).unwrap_err();
        assert!(matches!(e, Error::SeveralChannels { .. }));
        let e = channel(&cs, Some(&sel(b"nope"))).unwrap_err().to_string();
        assert!(e.starts_with("no channel is @nope: ours are"), "{e}");
    }

    #[test]
    fn a_tag_reads_as_text_only_when_printable() {
        assert_eq!(tag_label(&Tag::from(b"gw".to_vec())), "@gw");
        assert_eq!(tag_label(&Tag::from(vec![0xff, 0x00])), "ff00");
        assert_eq!(tag_label(&Tag::from(b"a\nb".to_vec())), "610a62");
    }
}
