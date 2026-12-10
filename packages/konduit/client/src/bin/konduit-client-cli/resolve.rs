//! Choosing what a command acts on: a key, an adaptor, a channel. Given by its selector, or,
//! without one, the only one there is; otherwise an error naming them. One place for every
//! command, so they choose alike.

use crate::args::ChannelSel;
use cardano_sdk::SigningKey;
pub use konduit_client::view::{ChannelRef, tag_label};
use konduit_core::{Keytag, Tag};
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
    #[error("{}", no_channel(wanted, known, opening.as_deref(), *cached))]
    NoChannel {
        wanted: String,
        known: Vec<String>,
        /// An open of the channel wanted, queued or sent: why none of ours is it yet.
        opening: Option<Box<Opening>>,
        /// Whether ours are as the cache last had them, with no chain configured to ask.
        cached: bool,
    },
    #[error("more than one channel {wanted}: {}; name one with --channel", known.join(", "))]
    SeveralChannels { wanted: String, known: Vec<String> },
}

fn no_channel(wanted: &str, known: &[String], opening: Option<&Opening>, cached: bool) -> String {
    match opening {
        Some(Opening {
            tag,
            txid: Some(txid),
            ..
        }) => format!("{tag} is opening in tx {txid}, not seen on chain yet"),
        Some(Opening {
            tag, txid: None, ..
        }) => format!("{tag} is queued to open; l1 submit"),
        None => format!(
            "no channel {wanted}: {}{}",
            if known.is_empty() {
                "none known for our keys".to_string()
            } else {
                format!("ours are {}", known.join(", "))
            },
            if cached {
                "; the cache may be out of date (run status with a chain configured)"
            } else {
                ""
            }
        ),
    }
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

/// One of our channels, as a choice is made among them.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub at: ChannelRef,
    pub keytag: Keytag,
    /// As the chain last showed it.
    pub stage: String,
}

/// A channel not on chain yet: queued to open, or sent in tx `txid`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opening {
    pub keytag: Keytag,
    /// As `--channel` takes it.
    pub tag: String,
    /// The tx it was sent in; none while it's only queued.
    pub txid: Option<String>,
}

/// What a channel is chosen among: ours, and, to say why one wanted isn't there, the opens
/// not on chain yet.
pub struct Known<'a> {
    pub channels: &'a [Candidate],
    pub opening: &'a [Opening],
    /// Whether `channels` are the cache's, with no chain configured to ask.
    pub cached: bool,
}

/// The channel `given` names among ours (its tag, or its keytag), open or not. Without
/// `given`, the only open one.
pub fn channel(known: &Known, given: Option<&ChannelSel>) -> Result<Keytag, Error> {
    let candidates = known.channels;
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
            opening: given.and_then(|sel| {
                known
                    .opening
                    .iter()
                    .find(|o| sel.matches(&o.keytag))
                    .map(|o| Box::new(o.clone()))
            }),
            cached: known.cached,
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
        let keytag = Keytag::new(&konduit_core::VerifyingKey::from([key; 32]), &tag);
        Candidate {
            at: ChannelRef {
                keytag: keytag.clone(),
                tag: tag_label(&tag),
                key: format!("k{key}"),
                adaptor: "gateway".to_string(),
            },
            keytag,
            stage: stage.to_string(),
        }
    }

    fn ours(channels: &[Candidate]) -> Known<'_> {
        Known {
            channels,
            opening: &[],
            cached: false,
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
        assert_eq!(channel(&ours(&cs), None).unwrap(), cs[1].keytag);
        let cs = [
            candidate(0xaa, b"a", "Opened"),
            candidate(0xbb, b"b", "Opened"),
        ];
        let e = channel(&ours(&cs), None).unwrap_err().to_string();
        assert!(
            e.contains("key k170") && e.contains("tag @a") && e.contains("tag @b"),
            "{e}"
        );
        assert_eq!(
            channel(&ours(&[]), None).unwrap_err().to_string(),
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
        assert_eq!(
            channel(&ours(&cs), Some(&sel(b"smoke"))).unwrap(),
            cs[2].keytag
        );
        assert_eq!(
            channel(&ours(&cs), Some(&sel(cs[1].keytag.as_ref()))).unwrap(),
            cs[1].keytag
        );
        let e = channel(&ours(&cs), Some(&sel(b"demo"))).unwrap_err();
        assert!(matches!(e, Error::SeveralChannels { .. }));
        let e = channel(&ours(&cs), Some(&sel(b"nope")))
            .unwrap_err()
            .to_string();
        assert!(e.starts_with("no channel is @nope: ours are"), "{e}");
    }

    #[test]
    fn a_channel_not_on_chain_yet_says_why() {
        let cs = [candidate(0xaa, b"demo", "Opened")];
        let opening = |tag: &[u8], txid: Option<&str>| Opening {
            keytag: candidate(0xaa, tag, "").keytag,
            tag: tag_label(&Tag::from(tag.to_vec())),
            txid: txid.map(str::to_string),
        };
        let pending = [opening(b"demo2", Some("a47f")), opening(b"demo3", None)];
        let known = Known {
            channels: &cs,
            opening: &pending,
            cached: false,
        };
        let e = |given: &[u8]| channel(&known, Some(&sel(given))).unwrap_err().to_string();
        assert_eq!(
            e(b"demo2"),
            "@demo2 is opening in tx a47f, not seen on chain yet"
        );
        assert_eq!(e(b"demo3"), "@demo3 is queued to open; l1 submit");
        assert!(e(b"demo4").starts_with("no channel is @demo4: ours are"));
        // Without a chain to ask, the cache may just be behind.
        let known = Known {
            cached: true,
            ..known
        };
        let e = channel(&known, Some(&sel(b"demo4")))
            .unwrap_err()
            .to_string();
        assert!(
            e.ends_with("; the cache may be out of date (run status with a chain configured)"),
            "{e}"
        );
    }

    #[test]
    fn a_tag_reads_as_text_only_when_printable() {
        assert_eq!(tag_label(&Tag::from(b"gw".to_vec())), "@gw");
        assert_eq!(tag_label(&Tag::from(vec![0xff, 0x00])), "ff00");
        assert_eq!(tag_label(&Tag::from(b"a\nb".to_vec())), "610a62");
    }
}
