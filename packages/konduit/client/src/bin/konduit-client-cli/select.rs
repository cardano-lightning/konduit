//! Choosing what a command acts on: a key, an adaptor, a channel. Given by flag, or, if not,
//! the only one there is; otherwise an error naming them, so the user can say which.

use anyhow::anyhow;
use konduit_core::Keytag;
use std::collections::BTreeMap;

/// The entry of `items` named `given`, or, without one, the only entry. `what` is their kind,
/// `flag` the flag that chooses (none: the command can't), `hint` what to do about none.
pub fn named<'a, T>(
    items: &'a BTreeMap<String, T>,
    given: Option<&str>,
    what: &str,
    flag: Option<&str>,
    hint: &str,
) -> anyhow::Result<(&'a String, &'a T)> {
    let names = || items.keys().cloned().collect::<Vec<_>>().join(", ");
    if let Some(name) = given {
        return items.get_key_value(name).ok_or_else(|| {
            if items.is_empty() {
                anyhow!("no {what} `{name}`: none configured: {hint}")
            } else {
                anyhow!("no {what} `{name}`: configured are {}", names())
            }
        });
    }
    let mut iter = items.iter();
    match (iter.next(), iter.next()) {
        (None, _) => Err(anyhow!("no {what} configured: {hint}")),
        (Some(one), None) => Ok(one),
        (Some(_), Some(_)) => Err(match flag {
            Some(flag) => anyhow!(
                "several {what}s configured ({}): choose one with `--{flag} <name>`",
                names()
            ),
            None => anyhow!(
                "several {what}s configured ({}), and this command can't choose between them",
                names()
            ),
        }),
    }
}

/// One of our channels, as a choice is made among them.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub keytag: Keytag,
    /// The name of its key.
    pub key: String,
    /// As the chain last showed it; `None` before it has.
    pub stage: Option<String>,
}

impl Candidate {
    /// Open, or not yet seen on chain (so, being opened).
    pub fn is_open(&self) -> bool {
        self.stage.as_deref().is_none_or(|s| s == "Opened")
    }

    fn describe(&self) -> String {
        format!(
            "{} ({}, {})",
            self.keytag,
            self.key,
            self.stage.as_deref().unwrap_or("not yet on chain")
        )
    }
}

/// Why no one channel was chosen.
#[derive(Debug)]
pub enum NoChannel {
    /// Nothing to choose from: the chain may know better than the cache.
    None(String),
    /// More than one, and nothing to tell them apart.
    Many(String),
}

impl std::fmt::Display for NoChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None(s) | Self::Many(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for NoChannel {}

fn list(candidates: &[&Candidate]) -> String {
    candidates
        .iter()
        .map(|c| c.describe())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The channel whose keytag (hex) starts with `given`, among all of ours; or, without
/// `given`, the only open one.
pub fn channel(candidates: &[Candidate], given: Option<&str>) -> Result<Keytag, NoChannel> {
    let all: Vec<&Candidate> = candidates.iter().collect();
    match given {
        Some(prefix) => {
            let prefix = prefix.to_lowercase();
            let matches: Vec<&Candidate> = candidates
                .iter()
                .filter(|c| c.keytag.to_hex().starts_with(&prefix))
                .collect();
            match matches.as_slice() {
                [] if all.is_empty() => Err(NoChannel::None(format!(
                    "no channel starts with `{prefix}`: none known for our keys: open one with `l1 open`, or find them with `l1 channels`"
                ))),
                [] => Err(NoChannel::None(format!(
                    "no channel starts with `{prefix}`: ours are {}",
                    list(&all)
                ))),
                [one] => Ok(one.keytag.clone()),
                many => Err(NoChannel::Many(format!(
                    "`{prefix}` is ambiguous: it starts {}; give more of the keytag",
                    list(many)
                ))),
            }
        }
        None => {
            let open: Vec<&Candidate> = candidates.iter().filter(|c| c.is_open()).collect();
            match open.as_slice() {
                [] if all.is_empty() => Err(NoChannel::None(
                    "no channel known for our keys: open one with `l1 open`, or find them with `l1 channels`"
                        .to_string(),
                )),
                [] => Err(NoChannel::None(format!(
                    "no open channel: ours are {}; choose one with `--channel <keytag prefix>`",
                    list(&all)
                ))),
                [one] => Ok(one.keytag.clone()),
                many => Err(NoChannel::Many(format!(
                    "several open channels ({}): choose one with `--channel <keytag prefix>`",
                    list(many)
                ))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use konduit_core::{Tag, VerifyingKey};

    fn map(names: &[&str]) -> BTreeMap<String, u8> {
        names.iter().map(|n| (n.to_string(), 0)).collect()
    }

    fn err<T: std::fmt::Debug>(r: anyhow::Result<T>) -> String {
        r.unwrap_err().to_string()
    }

    #[test]
    fn a_name_omitted_means_the_only_one() {
        let one = map(&["alice"]);
        assert_eq!(
            named(&one, None, "key", Some("key"), "h").unwrap().0,
            "alice"
        );
    }

    #[test]
    fn a_name_omitted_among_several_is_an_error_listing_them() {
        let two = map(&["alice", "bob"]);
        let e = err(named(&two, None, "key", Some("key"), "h"));
        assert!(e.contains("alice, bob") && e.contains("--key"), "{e}");
        let e = err(named(&two, None, "key", None, "h"));
        assert!(
            e.contains("alice, bob") && e.contains("can't choose"),
            "{e}"
        );
    }

    #[test]
    fn none_configured_gives_the_hint() {
        let none = map(&[]);
        let e = err(named(&none, None, "adaptor", Some("adaptor"), "add one"));
        assert!(e.contains("no adaptor configured: add one"), "{e}");
        let e = err(named(
            &none,
            Some("x"),
            "adaptor",
            Some("adaptor"),
            "add one",
        ));
        assert!(e.contains("`x`") && e.contains("add one"), "{e}");
    }

    #[test]
    fn a_name_given_is_taken_or_refused_listing_them() {
        let two = map(&["gateway", "merchant"]);
        let got = named(&two, Some("merchant"), "adaptor", Some("adaptor"), "h");
        assert_eq!(got.unwrap().0, "merchant");
        let e = err(named(&two, Some("gate"), "adaptor", Some("adaptor"), "h"));
        assert!(
            e.contains("`gate`") && e.contains("gateway, merchant"),
            "{e}"
        );
    }

    fn candidate(key: u8, tag: &[u8], stage: Option<&str>) -> Candidate {
        let vk = VerifyingKey::from([key; 32]);
        Candidate {
            keytag: Keytag::new(&vk, &Tag::from(tag.to_vec())),
            key: format!("k{key}"),
            stage: stage.map(str::to_string),
        }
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
        assert!(matches!(e, NoChannel::Many(_)));
        let e = e.to_string();
        assert!(
            e.contains(&cs[0].keytag.to_hex())
                && e.contains(&cs[1].keytag.to_hex())
                && !e.contains(&cs[2].keytag.to_hex())
                && e.contains("--channel"),
            "{e}"
        );
    }

    #[test]
    fn no_channel_or_none_open_is_an_error() {
        assert!(matches!(channel(&[], None), Err(NoChannel::None(_))));
        let cs = [candidate(0xaa, b"a", Some("Responded"))];
        let e = channel(&cs, None).unwrap_err();
        assert!(matches!(e, NoChannel::None(_)));
        assert!(e.to_string().contains(&cs[0].keytag.to_hex()), "{e}");
    }

    #[test]
    fn a_prefix_picks_any_of_ours_open_or_not() {
        let cs = [
            candidate(0xaa, b"a", Some("Opened")),
            candidate(0xab, b"b", Some("Closed")),
        ];
        assert_eq!(channel(&cs, Some("AB")).unwrap(), cs[1].keytag);
        assert_eq!(channel(&cs, Some("aaaa")).unwrap(), cs[0].keytag);
    }

    #[test]
    fn an_ambiguous_or_unmatched_prefix_is_an_error() {
        let cs = [
            candidate(0xaa, b"a", Some("Opened")),
            candidate(0xab, b"b", Some("Opened")),
        ];
        let e = channel(&cs, Some("a")).unwrap_err();
        assert!(matches!(e, NoChannel::Many(_)));
        assert!(e.to_string().contains("ambiguous"), "{e}");
        let e = channel(&cs, Some("ff")).unwrap_err();
        assert!(matches!(e, NoChannel::None(_)));
        assert!(e.to_string().contains(&cs[0].keytag.to_hex()), "{e}");
        assert!(matches!(channel(&[], Some("ff")), Err(NoChannel::None(_))));
    }
}
