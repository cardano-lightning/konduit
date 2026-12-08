//! `status`: the wallet, the named adaptors, and each of our channels on both layers, in one
//! report. What it is made of is gathered by `Ctx::run_status`; this is its shape, its text,
//! and when `l1 step` will work on a closed channel.
//!
//! The JSON is a contract (amounts in lovelace, times in ms since the unix epoch):
//!
//! ```json
//! {
//!   "wallet": { "address": "addr_test1…", "lovelace": 990000000 },
//!   "adaptors": { "gateway": { "url": "http://127.0.0.1:5663", "reachable": true } },
//!   "l1_source": "chain",
//!   "channels": [{
//!     "keytag": "…", "key": "consumer", "tag": "736d6f6b65", "tag_text": "smoke",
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
//! `wallet.lovelace` (no chain), `adaptors.*.error`, `l1_error`, `tag_text` (not printable),
//! `l1`, `l2`, `spendable`, `l2_error`, `step` (open channels), `step.after_ms`,
//! `step.end_after_ms`. `l1_source` is `chain` (synced now) or `cache` (the chain couldn't be
//! asked: `l1_error` says why). `l2_status` is `fetched` (asked now; `l2` is the adaptor's
//! answer), `not_seen` (the adaptor doesn't know the channel yet), `no_squash` (it knows it,
//! but has no squash from us yet: `l2 squash` sends a null one), `adaptor_unknown` (no named
//! adaptor has its key), `adaptor_ambiguous`, `adaptor_unreachable`, or `failed` (`l2_error`).
//! Without `fetched`, `l2` is what the cache last had.

use crate::output::{Text, ada};
use konduit_client::cache::L2Snapshot;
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
    pub keytag: String,
    /// The name of its key.
    pub key: String,
    /// Hex.
    pub tag: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag_text: Option<String>,
    /// A name, `unknown <key prefix>`, or `ambiguous`.
    pub adaptor: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l1: Option<L1>,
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
    /// Only for an open channel, with L1 known too: see [`spendable`].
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

/// What `l1 step` will do to a closed channel, and when.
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

/// When `l1 step` will work on a channel in `stage`, as of `now`, building txs valid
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

/// What an open channel has left to pay with: its amount on chain, less what the adaptor is
/// owed beyond what it has already subbed (the squash less the datum's `subbed`), less the
/// cheques held beyond the squash. `None` once closed: nothing more can be paid.
/// (`Snapshot::spendable` can't count `subbed`, so it underreports after a sub.)
pub fn spendable(stage: &Stage, amount: u64, l2: &L2Snapshot) -> Option<u64> {
    let Stage::Opened(subbed, _) = stage else {
        return None;
    };
    let owed = l2.squash.amount().saturating_sub(*subbed);
    Some(amount.saturating_sub(owed).saturating_sub(l2.held))
}

/// `ms` (since the unix epoch) as a UTC time, and how far off it is from `now_ms`.
fn when(ms: u64, now_ms: u64) -> String {
    let secs = ms / 1000;
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = civil(days as i64);
    let clock = format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    );
    let rel = |s: u64| match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {}s", s / 60, s % 60),
        _ => format!("{}h {}m", s / 3600, s % 3600 / 60),
    };
    if ms > now_ms {
        format!("{clock}, in {}", rel((ms - now_ms).div_ceil(1000)))
    } else {
        format!("{clock}, {} ago", rel((now_ms - ms) / 1000))
    }
}

/// Days since the unix epoch as a (proleptic Gregorian) date.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

impl Status {
    /// The text, as of `now_ms`.
    pub fn text_at(&self, now_ms: u64) -> String {
        let mut out = Vec::new();
        let address = self
            .wallet
            .address
            .as_deref()
            .unwrap_or("(no network configured)");
        let balance = self
            .wallet
            .lovelace
            .map_or("balance unknown (no chain)".to_string(), ada);
        out.push(format!("wallet {address}: {balance}"));
        if self.adaptors.is_empty() {
            out.push("adaptors: none configured".to_string());
        }
        for (name, a) in &self.adaptors {
            let state = match (&a.error, a.reachable) {
                (_, true) => "reachable".to_string(),
                (Some(e), false) => format!("unreachable: {e}"),
                (None, false) => "unreachable".to_string(),
            };
            out.push(format!("adaptor {name} ({}): {state}", a.url));
        }
        match (self.l1_source, &self.l1_error) {
            (Source::Chain, _) => {}
            (Source::Cache, Some(e)) => out.push(format!("chain not asked ({e}): L1 as cached")),
            (Source::Cache, None) => out.push("chain not asked: L1 as cached".to_string()),
        }
        if self.channels.is_empty() {
            out.push("no channels for our keys: open one with `l1 open`".to_string());
        }
        for c in &self.channels {
            out.push(String::new());
            let name = c
                .tag_text
                .as_ref()
                .map_or_else(|| c.tag.clone(), |t| format!("@{t}"));
            out.push(format!(
                "channel {name} (key {}, adaptor {})",
                c.key, c.adaptor
            ));
            out.push(format!("  keytag {}", c.keytag));
            if c.tag_text.is_some() {
                out.push(format!("  tag    {}", c.tag));
            }
            match &c.l1 {
                Some(l1) => out.push(format!("  L1     {} {}", l1.stage, ada(l1.amount))),
                None => out.push("  L1     not on chain yet".to_string()),
            }
            let seen = match c.l2_status {
                L2Status::Fetched => "adaptor sees it".to_string(),
                L2Status::NotSeen => "adaptor doesn't see it yet".to_string(),
                L2Status::NoSquash => {
                    "adaptor sees it, but has no squash from us yet: `l2 squash` sends one"
                        .to_string()
                }
                L2Status::AdaptorUnknown => {
                    "adaptor unknown: add it with `adaptor add <name> <url>`".to_string()
                }
                L2Status::AdaptorAmbiguous => {
                    "adaptor ambiguous: choose one with `select <name>`".to_string()
                }
                L2Status::AdaptorUnreachable => "adaptor unreachable".to_string(),
                L2Status::Failed => format!(
                    "asking the adaptor failed: {}",
                    c.l2_error.as_deref().unwrap_or("?")
                ),
            };
            match &c.l2 {
                Some(l2) => {
                    let spendable = l2
                        .spendable
                        .map_or(String::new(), |s| format!(", spendable {}", ada(s)));
                    let cached = if c.l2_status == L2Status::Fetched {
                        String::new()
                    } else {
                        format!(" (cached, {})", when(l2.seen_at_ms, now_ms))
                    };
                    out.push(format!(
                        "  L2     squash {} at index {}, held {}{spendable}{cached}",
                        ada(l2.squash_amount),
                        l2.squash_index,
                        ada(l2.held)
                    ));
                    out.push(format!("         {seen}"));
                }
                None => out.push(format!("  L2     {seen}")),
            }
            if let Some(step) = &c.step {
                out.push(format!("  step   {}", step_text(step, now_ms)));
            }
        }
        out.join("\n")
    }
}

fn step_text(step: &Step, now_ms: u64) -> String {
    let est = if step.estimate { " (estimate)" } else { "" };
    let after = step.after_ms.map(|ms| when(ms, now_ms));
    match (step.action, step.ready, after) {
        (StepAction::End, _, _) => "`l1 step` ends it now".to_string(),
        (StepAction::Elapse, true, _) => {
            format!("`l1 step` elapses it now{est}, unless the adaptor responds first")
        }
        (StepAction::Elapse, false, after) => format!(
            "`l1 step` elapses it from {}{est}, unless the adaptor responds first",
            after.unwrap_or_default()
        ),
        (StepAction::Expire, ready, after) => {
            let from = if ready {
                "now".to_string()
            } else {
                format!("from {}", after.unwrap_or_default())
            };
            let end = step.end_after_ms.map_or(String::new(), |ms| {
                format!("; ends from {}", when(ms, now_ms))
            });
            format!("`l1 step` expires pending cheques {from}{est}{end}")
        }
    }
}

impl Text for Status {
    fn text(&self) -> String {
        let now = web_time::SystemTime::now()
            .duration_since(web_time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        self.text_at(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
                        error: Some("connection refused".into()),
                    },
                ),
            ]),
            l1_source: Source::Chain,
            l1_error: None,
            channels: vec![
                Channel {
                    keytag: "aa".into(),
                    key: "consumer".into(),
                    tag: "736d6f6b65".into(),
                    tag_text: Some("smoke".into()),
                    adaptor: "gateway".into(),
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
                    l2_status: L2Status::Fetched,
                    l2_error: None,
                    step: step(
                        &Stage::Closed(0, vec![], Duration::from_millis(NOW + 90_000)),
                        now(),
                        WINDOW,
                    ),
                },
                Channel {
                    keytag: "bb".into(),
                    key: "consumer".into(),
                    tag: "ff00".into(),
                    tag_text: None,
                    adaptor: "merchant".into(),
                    l1: Some(L1 {
                        stage: "Opened".into(),
                        amount: 5_000_000,
                    }),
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
        assert_eq!(
            keys(c),
            "adaptor,key,keytag,l1,l2,l2_status,step,tag,tag_text"
        );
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

    #[test]
    fn the_text_reads_in_ada_with_the_step_time() {
        let text = sample().text_at(NOW);
        for want in [
            "wallet addr_test1xyz: 990.000000 ada",
            "adaptor merchant (http://127.0.0.1:5664): unreachable: connection refused",
            "channel @smoke (key consumer, adaptor gateway)",
            "  tag    736d6f6b65",
            "  L1     Closed 8.994677 ada",
            "squash 1.005323 ada at index 2, held 0.000000 ada, spendable 7.989354 ada",
            "adaptor sees it",
            "elapses it from 2025-12-08 10:35:20 UTC, in 2m 0s (estimate)",
            "channel ff00 (key consumer, adaptor merchant)",
            "  L2     adaptor unreachable",
        ] {
            assert!(text.contains(want), "missing {want:?} in:\n{text}");
        }
    }

    #[test]
    fn spendable_counts_what_was_subbed_and_only_while_open() {
        let l2 = L2Snapshot {
            squash: konduit_core::SquashBody::new(3_000, 2, Default::default()).unwrap(),
            held: 500,
            seen_at: now(),
        };
        // 1000 of the squash already subbed (and gone from the amount).
        let opened = Stage::Opened(1_000, vec![]);
        assert_eq!(spendable(&opened, 9_000, &l2), Some(9_000 - 2_000 - 500));
        assert_eq!(spendable(&Stage::Responded(0, vec![]), 9_000, &l2), None);
    }

    #[test]
    fn dates_are_civil() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_430), (2025, 12, 8));
        assert_eq!(civil(11_016), (2000, 2, 29));
    }
}
