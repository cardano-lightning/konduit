//! `status`: the wallet, the named adaptors, and each of our channels on both layers, in one
//! report. What it is made of is gathered by `Ctx::run_status`; this is its shape, its text,
//! and when a closed channel can take its next step.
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
//!     "l1": { "stage": "Responded", "amount": 8994677 },
//!     "l2": { "squash_amount": 1005323, "squash_index": 2, "held": 0,
//!             "seen_at_ms": 1765190000000 },
//!     "l2_status": "fetched",
//!     "step": { "action": "end", "ready": true, "estimate": false }
//!   }]
//! }
//! ```
//!
//! Optional fields are left out, never null: `wallet.address` (no network configured),
//! `wallet.lovelace` (no chain, or `wallet.error`), `wallet.error`, `adaptors.*.error`, `l1_error`,
//! `l2`, `spendable`, `l2_error`, `step` (open channels), `step.after_ms`,
//! `step.end_after_ms`. `l1_source` is `chain` (synced now) or `cache` (the chain couldn't be
//! asked: `l1_error` says why). `l2_status` is `fetched` (asked now; `l2` is the adaptor's
//! answer), `not_seen` (the adaptor doesn't know the channel yet), `no_squash` (it knows it,
//! but has no squash from us yet: `l2 squash` sends a null one), `adaptor_unknown` (no named
//! adaptor has its key), `adaptor_ambiguous`, `adaptor_unreachable`, or `failed` (`l2_error`).
//! Without `fetched`, `l2` is what the cache last had.

use crate::resolve::ChannelRef;
use konduit_core::{Duration, Stage};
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
    pub l1: L1,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l2: Option<L2>,
    pub l2_status: L2Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l2_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<Step>,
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

/// The step a closed channel can take next (`l1 elapse`, `end`, `expire`), and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Step {
    pub action: StepAction,
    /// Whether it would work now, by the estimate.
    pub ready: bool,
    /// Not before (ms since the unix epoch). None: no time bound.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_ms: Option<u64>,
    /// An expire leaves the rest pending: ending takes another step, after this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_after_ms: Option<u64>,
    /// The time is ours, not the chain's: see [`step`].
    pub estimate: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepAction {
    /// A closed channel's close period is up: the consumer takes it all back.
    Elapse,
    /// A responded channel with nothing pending: the consumer takes the rest.
    End,
    /// A responded channel's pending cheques time out.
    Expire,
}

/// When the next step can be taken on a channel in `stage`, as of `now`, building txs valid
/// `window` either side of now (`l1::Tuning::window`). `None` for an open channel.
///
/// A tx's validity starts `window` before it is built, and the validator wants that start
/// past the deadline: past `elapse_at` to elapse (the datum's, which is the close tx's upper
/// bound plus the close period: so ~close period + 2×window after the close, as seen live),
/// past every pending's timeout to end, past one's to expire. So the time is the deadline
/// plus `window`. It is an estimate: the chain judges by slots, not our clock, and an adaptor
/// may respond to a closed channel first (then it's `Responded`, and this changes).
pub fn step(stage: &Stage, now: Duration, window: Duration) -> Option<Step> {
    let ms = |d: Duration| u64::from(d.saturating_add(window));
    let at = |d: Duration| (ms(d), u64::from(now) > ms(d));
    match stage {
        Stage::Opened(..) => None,
        Stage::Closed(_, _, elapse_at) => {
            let (after, ready) = at(*elapse_at);
            Some(Step {
                action: StepAction::Elapse,
                ready,
                after_ms: Some(after),
                end_after_ms: None,
                estimate: true,
            })
        }
        Stage::Responded(_, pendings) if pendings.is_empty() => Some(Step {
            action: StepAction::End,
            ready: true,
            after_ms: None,
            end_after_ms: None,
            estimate: false,
        }),
        Stage::Responded(_, pendings) => {
            let first = pendings.iter().map(|p| p.timeout).min().expect("some");
            let last = pendings.iter().map(|p| p.timeout).max().expect("some");
            let (after, ready) = at(first);
            Some(Step {
                action: StepAction::Expire,
                ready,
                after_ms: Some(after),
                end_after_ms: Some(ms(last)),
                estimate: true,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use konduit_core::Keytag;
    use konduit_core::{Lock, Pending};

    const NOW: u64 = 1_765_190_000_000;
    const WINDOW: Duration = Duration(std::time::Duration::from_secs(30));

    fn now() -> Duration {
        Duration::from_millis(NOW)
    }

    fn pending(timeout_ms: u64) -> Pending {
        Pending::new(1, Duration::from_millis(timeout_ms), Lock([0; 32]))
    }

    #[test]
    fn an_open_channel_has_no_step() {
        assert_eq!(step(&Stage::Opened(0, vec![]), now(), WINDOW), None);
    }

    #[test]
    fn a_closed_channel_elapses_a_window_after_its_deadline() {
        let elapse_at = NOW + 60_000;
        let s = step(
            &Stage::Closed(0, vec![], Duration::from_millis(elapse_at)),
            now(),
            WINDOW,
        )
        .unwrap();
        assert_eq!(s.action, StepAction::Elapse);
        assert_eq!(s.after_ms, Some(elapse_at + 30_000));
        assert!(!s.ready && s.estimate);
        // Past it, by the window too: ready.
        let s = step(
            &Stage::Closed(0, vec![], Duration::from_millis(NOW - 30_001)),
            now(),
            WINDOW,
        )
        .unwrap();
        assert!(s.ready);
    }

    #[test]
    fn a_responded_channel_ends_now_or_expires_first() {
        let s = step(&Stage::Responded(0, vec![]), now(), WINDOW).unwrap();
        assert_eq!(
            (s.action, s.ready, s.after_ms),
            (StepAction::End, true, None)
        );
        let s = step(
            &Stage::Responded(2, vec![pending(NOW + 10_000), pending(NOW + 99_000)]),
            now(),
            WINDOW,
        )
        .unwrap();
        assert_eq!(s.action, StepAction::Expire);
        assert_eq!(s.after_ms, Some(NOW + 40_000));
        assert_eq!(s.end_after_ms, Some(NOW + 129_000));
        assert!(!s.ready);
    }

    fn sample() -> Status {
        Status {
            wallet: Wallet {
                address: Some("addr_test1xyz".into()),
                lovelace: Some(990_000_000),
                error: None,
            },
            adaptors: BTreeMap::from([
                (
                    "gateway".to_string(),
                    Adaptor {
                        url: "http://127.0.0.1:5663".into(),
                        reachable: true,
                        error: None,
                    },
                ),
                (
                    "merchant".to_string(),
                    Adaptor {
                        url: "http://127.0.0.1:5664".into(),
                        reachable: false,
                        error: Some("unreachable (connection refused)".into()),
                    },
                ),
            ]),
            l1_source: Source::Chain,
            l1_error: None,
            channels: vec![
                Channel {
                    at: ChannelRef {
                        keytag: Keytag::try_from(vec![0xaa; 33]).unwrap(),
                        key: "consumer".into(),
                        tag: "@smoke".into(),
                        adaptor: "gateway".into(),
                    },
                    l1: L1 {
                        stage: "Closed".into(),
                        amount: 8_994_677,
                    },
                    l2: Some(L2 {
                        squash_amount: 1_005_323,
                        squash_index: 2,
                        held: 0,
                        spendable: Some(7_989_354),
                        seen_at_ms: NOW,
                    }),
                    l2_status: L2Status::Fetched,
                    l2_error: None,
                    step: step(
                        &Stage::Closed(0, vec![], Duration::from_millis(NOW + 90_000)),
                        now(),
                        WINDOW,
                    ),
                },
                Channel {
                    at: ChannelRef {
                        keytag: Keytag::try_from(vec![0xbb; 33]).unwrap(),
                        key: "consumer".into(),
                        tag: "ff00".into(),
                        adaptor: "merchant".into(),
                    },
                    l1: L1 {
                        stage: "Opened".into(),
                        amount: 5_000_000,
                    },
                    l2: None,
                    l2_status: L2Status::AdaptorUnreachable,
                    l2_error: None,
                    step: None,
                },
            ],
        }
    }

    /// The output contract: these keys, these spellings, lovelace and ms as integers, and
    /// nothing null.
    #[test]
    fn the_json_is_the_documented_shape() {
        let v = serde_json::to_value(sample()).unwrap();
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
        assert_eq!(v["wallet"]["lovelace"], 990_000_000);
        assert_eq!(keys(&v["adaptors"]["gateway"]), "reachable,url");
        assert_eq!(keys(&v["adaptors"]["merchant"]), "error,reachable,url");
        assert_eq!(v["l1_source"], "chain");
        let c = &v["channels"][0];
        assert_eq!(keys(c), "adaptor,key,keytag,l1,l2,l2_status,step,tag");
        assert_eq!(keys(&c["l1"]), "amount,stage");
        assert_eq!(
            keys(&c["l2"]),
            "held,seen_at_ms,spendable,squash_amount,squash_index"
        );
        assert_eq!(c["l2"]["spendable"], 7_989_354);
        assert_eq!(c["l2_status"], "fetched");
        assert_eq!(keys(&c["step"]), "action,after_ms,estimate,ready");
        assert_eq!(c["step"]["action"], "elapse");
        assert_eq!(c["step"]["after_ms"], NOW + 120_000);
        let c = &v["channels"][1];
        assert_eq!(keys(c), "adaptor,key,keytag,l1,l2_status,tag");
        assert_eq!(c["l2_status"], "adaptor_unreachable");
        assert!(!serde_json::to_string(&v).unwrap().contains("null"));
    }
}
