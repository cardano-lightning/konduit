//! `status`: the wallet, the named adaptors, and each of our channels on both layers, in one
//! report. What it is made of is gathered by `Ctx::run_status`; this is its shape.
//!
//! The JSON is a contract (amounts in lovelace, times in ms since the unix epoch):
//!
//! ```json
//! {
//!   "wallet": { "address": "addr_test1…", "lovelace": 990000000 },
//!   "adaptors": { "gateway": { "url": "http://127.0.0.1:5663", "reachable": true } },
//!   "l1_source": "chain",
//!   "channels": [{
//!     "keytag": "…", "key": "consumer", "tag": "@smoke",
//!     "adaptor": "gateway",
//!     "l1": { "stage": "Closed", "amount": 8994677 },
//!     "l2": { "squash_amount": 1005323, "squash_index": 2, "held": 0,
//!             "seen_at_ms": 1765190000000 },
//!     "l2_status": "fetched",
//!     "can": [{ "Elapse": { "after_ms": 1765190090000 } }],
//!     "queued": { "want": "Elapse" }
//!   }]
//! }
//! ```
//!
//! Optional fields are left out, never null: `wallet.address` (no network configured),
//! `wallet.lovelace` (no chain, or `wallet.error`), `wallet.error`, `adaptors.*.error`, `l1_error`,
//! `l1` and `l2_status` (a channel opening: queued or in flight, not on chain yet), `l2`,
//! `spendable`, `l2_error`, `can` (opening), `queued`, `in_flight`. `l1_source` is `chain`
//! (synced now) or `cache` (the chain couldn't be asked: `l1_error` says why). `l2_status` is
//! `fetched` (asked now; `l2` is the adaptor's answer), `not_seen` (the adaptor doesn't know the
//! channel yet), `no_squash` (it knows it, but has no squash from us yet: `l2 squash` sends a
//! null one), `adaptor_unknown` (no named adaptor has its key), `adaptor_ambiguous`,
//! `adaptor_unreachable`, or `failed` (`l2_error`). Without `fetched`, `l2` is what the cache
//! last had.
//!
//! `can` is what the consumer can do with the channel as the chain has it (tx2's `Can`, less the
//! adaptor's steps), with the chain's own deadlines: `after` (not before) and `before`. A step
//! is queued whenever; `l1 submit` takes it once the tx's validity window allows. `queued` is
//! the step (or open) waiting for `l1 submit`; `in_flight` the txid sent and not seen landing.

use crate::resolve::ChannelRef;
use konduit_client::view::Step;
use konduit_tx2::step::Can;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub wallet: Wallet,
    /// The named adaptors, by name.
    pub adaptors: BTreeMap<String, Adaptor>,
    pub l1_source: Source,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l1_error: Option<String>,
    pub channels: Vec<Channel>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Wallet {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lovelace: Option<u64>,
    /// Why the balance is unknown, if the chain was there to ask.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Adaptor {
    pub url: String,
    pub reachable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Where the L1 side of the report comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Chain,
    Cache,
}

#[derive(Debug, Clone, Serialize)]
pub struct Channel {
    #[serde(flatten)]
    pub at: ChannelRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l1: Option<L1>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l2: Option<L2>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l2_status: Option<L2Status>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l2_error: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub can: Vec<Can>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued: Option<Step>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_flight: Option<String>,
}
#[derive(Debug, Clone, Serialize)]
pub struct L1 {
    pub stage: String,
    pub amount: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct L2 {
    pub squash_amount: u64,
    pub squash_index: u64,
    /// Cheques out beyond the squash.
    pub held: u64,
    /// Only for an open channel, with L1 known too: see `Snapshot::spendable`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spendable: Option<u64>,
    pub seen_at_ms: u64,
}

/// Whether the channel's adaptor knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum L2Status {
    Fetched,
    NotSeen,
    NoSquash,
    AdaptorUnknown,
    AdaptorAmbiguous,
    AdaptorUnreachable,
    Failed,
}

#[cfg(test)]
mod tests {
    use super::*;
    use konduit_core::{Duration, Keytag};
    use konduit_tx2::step::Want;

    const NOW: u64 = 1_765_190_000_000;

    fn at(keytag: u8, tag: &str, adaptor: &str) -> ChannelRef {
        ChannelRef {
            keytag: Keytag::try_from(vec![keytag; 33]).unwrap(),
            key: "consumer".into(),
            tag: tag.into(),
            adaptor: adaptor.into(),
        }
    }

    fn sample() -> Status {
        let adaptor = |reachable: bool, error: Option<&str>| Adaptor {
            url: "http://127.0.0.1:5663".into(),
            reachable,
            error: error.map(Into::into),
        };
        Status {
            wallet: Wallet {
                address: Some("addr_test1xyz".into()),
                lovelace: Some(990_000_000),
                error: None,
            },
            adaptors: BTreeMap::from([
                ("gateway".to_string(), adaptor(true, None)),
                ("merchant".to_string(), adaptor(false, Some("unreachable"))),
            ]),
            l1_source: Source::Chain,
            l1_error: None,
            channels: vec![
                Channel {
                    at: at(0xaa, "@smoke", "gateway"),
                    l1: Some(L1 {
                        stage: "Closed".into(),
                        amount: 8_994_677,
                    }),
                    l2: Some(L2 {
                        squash_amount: 1_005_323,
                        squash_index: 2,
                        held: 0,
                        spendable: Some(7_989_354),
                        seen_at_ms: NOW,
                    }),
                    l2_status: Some(L2Status::Fetched),
                    l2_error: None,
                    can: vec![Can::Elapse {
                        after: Duration::from_millis(NOW + 90_000),
                    }],
                    queued: Some(Step::Want(Want::Elapse)),
                    in_flight: None,
                },
                Channel {
                    at: at(0xbb, "@shop", "merchant"),
                    l1: None,
                    l2: None,
                    l2_status: None,
                    l2_error: None,
                    can: vec![],
                    queued: None,
                    in_flight: Some("ab12".into()),
                },
            ],
        }
    }

    /// The output contract: these keys, these spellings, lovelace and ms as integers, and
    /// nothing null.
    #[test]
    fn the_json_is_the_documented_shape() {
        let v = crate::output::readable(serde_json::to_value(sample()).unwrap());
        let keys = |v: &serde_json::Value| {
            v.as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(",")
        };
        assert_eq!(keys(&v), "adaptors,channels,l1_source,wallet");
        assert_eq!(keys(&v["wallet"]), "address,lovelace");
        assert_eq!(keys(&v["adaptors"]["merchant"]), "error,reachable,url");
        let c = &v["channels"][0];
        assert_eq!(keys(c), "adaptor,can,key,keytag,l1,l2,l2_status,queued,tag");
        assert_eq!(c["l2"]["spendable"], 7_989_354);
        assert_eq!(c["can"][0]["Elapse"]["after_ms"], NOW + 90_000);
        assert_eq!(c["queued"]["want"], "Elapse");
        // Opening: not on chain yet, but it shows, with the tx it went in.
        let c = &v["channels"][1];
        assert_eq!(keys(c), "adaptor,in_flight,key,keytag,tag");
        assert_eq!(c["in_flight"], "ab12");
        assert!(!serde_json::to_string(&v).unwrap().contains("null"));
    }

    /// The text: deadlines as times, a step with no time bound by its name.
    #[test]
    fn can_renders_its_deadlines_as_times() {
        let can = vec![
            Can::Close,
            Can::End { after: None },
            Can::Expire {
                after: Duration::from_millis(NOW),
            },
        ];
        let v = crate::output::readable(serde_json::json!({ "can": can }));
        let text = crate::output::text(&v);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[..3], ["can:", "  - Close", "  - End"]);
        assert_eq!(lines[3], "  - Expire:");
        assert!(
            lines[4].starts_with("      after: 2025-12-08 10:33"),
            "{text}"
        );
    }
}
