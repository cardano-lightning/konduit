//! What each command returns, and the one place it is written.
//!
//! A command returns a typed value; [`Output::of`] turns it into json once, with durations as
//! integer ms (`<name>_ms`, [`readable`]); [`render`] writes that json, or its text. The text
//! is one generic walk of the same value ([`text`]), so there is no second wording to keep:
//! keys as written, lovelace fields ([`ADA`]) in ada, `*_at_ms` as UTC times, other `*_ms` as
//! spans. The one exception is `state dump`, which writes the file's bytes ([`Output::Raw`]).

use crate::resolve::ChannelRef;
use konduit_client::l2::SquashOutcome;
use konduit_l2_dto::{commit, info, quote};
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeMap, io::Write};

#[derive(Debug, Clone, Copy, Default, clap::ValueEnum)]
pub enum Format {
    /// One pretty-printed JSON document: for `jq` and scripts.
    #[default]
    Json,
    /// For a person.
    Text,
}

/// What a command returns, ready to write.
#[derive(Debug)]
pub enum Output {
    Value(Value),
    /// Bytes written as they are, whatever the format (`state dump`).
    Raw(Vec<u8>),
}

impl Output {
    pub fn of(value: impl Serialize) -> anyhow::Result<Self> {
        Ok(Self::Value(readable(serde_json::to_value(value)?)))
    }
}

/// `adaptor info`: what each adaptor asked said of itself, and those that didn't answer.
#[derive(Debug, Serialize)]
pub struct Infos {
    pub adaptors: BTreeMap<String, AdaptorInfo>,
    pub unreachable: BTreeMap<String, String>,
}

#[derive(Debug, Serialize)]
pub struct AdaptorInfo {
    pub url: String,
    #[serde(flatten)]
    pub info: info::Response,
}

/// `info`: the signing keys' verification keys, by name, and the wallet's key and address (if
/// the config names a network).
#[derive(Debug, Serialize)]
pub struct Info {
    pub keys: BTreeMap<String, String>,
    pub wallet_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wallet_address: Option<String>,
}

/// `state prune`.
#[derive(Debug, Serialize)]
pub struct Pruned {
    pub dropped: usize,
}

/// One thing queued: a step on a channel, or an open.
#[derive(Debug, Clone, Serialize)]
pub struct QueueEntry {
    pub channel: ChannelRef,
    /// `open`, `add`, `close`, `elapse`, `end` or `expire`.
    pub step: &'static str,
    /// Lovelace put in (open, add).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount: Option<u64>,
}

/// `l1 open|add|close|elapse|end|expire`: queued, nothing signed or submitted.
#[derive(Debug, Serialize)]
pub struct Queued {
    pub queued: QueueEntry,
}

/// Something queued that stays queued, and why.
#[derive(Debug, Clone, Serialize)]
pub struct Held {
    pub channel: ChannelRef,
    pub step: &'static str,
    pub why: String,
}

/// A tx submitted from the queue, not yet seen landing.
#[derive(Debug, Serialize)]
pub struct InFlightTx {
    pub txid: String,
    pub carried: Vec<QueueEntry>,
}

/// `l1 queue`.
#[derive(Debug, Serialize)]
pub struct QueueView {
    pub queued: Vec<QueueEntry>,
    pub in_flight: Vec<InFlightTx>,
}

/// `l1 unqueue`.
#[derive(Debug, Serialize)]
pub struct Unqueued {
    pub dropped: Vec<QueueEntry>,
    /// In-flight txs forgotten.
    pub forgot: Vec<String>,
}

/// What `l1 submit` is about to send, and what stays queued: what its prompt shows.
#[derive(Debug, Serialize)]
pub struct Preview<'a> {
    pub send: &'a [QueueEntry],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub kept: &'a [Held],
}

/// `l1 submit`: the tx submitted (not yet landed).
#[derive(Debug, Serialize)]
pub struct Submitted {
    pub txid: String,
    /// Ours it touches.
    pub channels: Vec<ChannelRef>,
    /// What it carried from the queue.
    pub carried: Vec<QueueEntry>,
    /// What stays queued, and why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<Held>,
}

/// `l2 squash`.
#[derive(Debug, Serialize)]
pub struct Squashed {
    pub channel: ChannelRef,
    pub squash: SquashOutcome,
}

/// What we asked the adaptor to pay.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "rail", rename_all = "snake_case")]
pub enum Ask {
    /// `amount` (lovelace) to the payee at `payee`, whose key is `payee_key`.
    Cln {
        payee: String,
        payee_key: String,
        amount: u64,
    },
    /// The invoice's `invoice_msat`, for `amount` lovelace.
    #[cfg_attr(not(feature = "bln"), allow(dead_code))]
    Bln { invoice_msat: u64, amount: u64 },
}

/// What a prompt to pay shows: the adaptor's offer.
#[derive(Debug, Serialize)]
pub struct Offer<'a> {
    pub adaptor: &'a str,
    pub ask: &'a Ask,
    pub quote: &'a quote::Response,
}

/// What a prompt to sign a squash shows: the adaptor's proposal, against what it holds now.
#[derive(Debug, Serialize)]
pub struct SquashOffer<'a> {
    pub adaptor: &'a str,
    pub squash_amount: u64,
    pub squash_index: u64,
    /// What the adaptor holds from us now.
    pub current_amount: u64,
    pub current_index: u64,
    /// Cheques it unlocked, which the squash takes in.
    pub unlocked: usize,
}

impl<'a> SquashOffer<'a> {
    pub fn new(adaptor: &'a str, proposal: &konduit_core::SquashProposal) -> Self {
        let (next, now) = (&proposal.proposal, proposal.current.body());
        Self {
            adaptor,
            squash_amount: next.amount(),
            squash_index: next.index(),
            current_amount: now.amount(),
            current_index: now.index(),
            unlocked: proposal.unlockeds.len(),
        }
    }
}

/// `l2 cln`, `l2 bln`: what we asked, the quote, what came of the commit, and the squash after.
#[derive(Debug, Serialize)]
pub struct Paid {
    pub channel: ChannelRef,
    pub ask: Ask,
    pub quote: quote::Response,
    pub outcome: commit::Response,
    pub squash: SquashOutcome,
}

// ---- json ---------------------------------------------------------------

/// Fields that are milliseconds already, but don't say so.
const MS_FIELDS: &[&str] = &["relative_timeout"];

/// A duration as serde writes one (`{secs, nanos}`), in milliseconds.
fn duration_ms(v: &Value) -> Option<u64> {
    let o = v.as_object().filter(|o| o.len() == 2)?;
    let secs = o.get("secs")?.as_u64()?;
    let nanos = o.get("nanos")?.as_u64()?;
    Some(secs.saturating_mul(1000).saturating_add(nanos / 1_000_000))
}

/// Every duration as integer ms, its field `<name>_ms` (in an array, just the number). Until
/// `Duration` serialises so itself (Backlog).
pub fn readable(v: Value) -> Value {
    match v {
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(k, v)| {
                    let ms = duration_ms(&v).or_else(|| {
                        MS_FIELDS
                            .contains(&k.as_str())
                            .then(|| v.as_u64())
                            .flatten()
                    });
                    match ms {
                        Some(ms) if !k.ends_with("_ms") => (format!("{k}_ms"), ms.into()),
                        Some(ms) => (k, ms.into()),
                        None => (k, readable(v)),
                    }
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|v| duration_ms(&v).map_or_else(|| readable(v), Value::from))
                .collect(),
        ),
        other => other,
    }
}

// ---- text ---------------------------------------------------------------

/// Fields in lovelace, shown in ada (D7: text shows ada; json keeps lovelace).
const ADA: &[&str] = &[
    "current_amount",
    "amount",
    "lovelace",
    "fee",
    "flat_fee",
    "held",
    "spendable",
    "squash_amount",
];

/// A json value as text: one `key: value` per line, nested values indented under their key,
/// list items behind `- `.
pub fn text(v: &Value) -> String {
    let mut out = String::new();
    walk(&mut out, v, 0, now_ms());
    out
}

fn walk(out: &mut String, v: &Value, indent: usize, now: u64) {
    let pad = " ".repeat(indent);
    match v {
        Value::Object(fields) => {
            for (k, v) in fields {
                if is_leaf(v) {
                    let (k, v) = scalar(k, v, now);
                    out.push_str(&format!("{pad}{k}: {v}\n"));
                } else {
                    out.push_str(&format!("{pad}{k}:\n"));
                    walk(out, v, indent + 2, now);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                if is_leaf(item) {
                    out.push_str(&format!("{pad}- {}\n", scalar("", item, now).1));
                } else {
                    let start = out.len();
                    walk(out, item, indent + 2, now);
                    out.replace_range(start + indent..start + indent + 2, "- ");
                }
            }
        }
        v => out.push_str(&format!("{pad}{}\n", scalar("", v, now).1)),
    }
}

/// A scalar, or an empty list or object: what fits on its key's line.
fn is_leaf(v: &Value) -> bool {
    match v {
        Value::Object(o) => o.is_empty(),
        Value::Array(a) => a.is_empty(),
        _ => true,
    }
}

/// A leaf as text, and its key as shown (a `_ms` suffix dropped once the value says the unit).
fn scalar<'a>(key: &'a str, v: &Value, now: u64) -> (&'a str, String) {
    let n = v.as_u64();
    match (n, key.strip_suffix("_ms")) {
        (Some(ms), Some(k)) if k.ends_with("_at") => (k, when(ms, now)),
        (Some(ms), Some(k)) => (k, span(ms)),
        (Some(lovelace), None) if ADA.contains(&key) => (key, ada(lovelace)),
        _ => (
            key,
            match v {
                Value::Null => "-".to_string(),
                Value::String(s) => s.clone(),
                Value::Array(_) | Value::Object(_) => "none".to_string(),
                v => v.to_string(),
            },
        ),
    }
}

pub fn now_ms() -> u64 {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Lovelace as ada, to the lovelace: `8.994677 ada`.
pub fn ada(lovelace: u64) -> String {
    format!("{}.{:06} ada", lovelace / 1_000_000, lovelace % 1_000_000)
}

/// Seconds as a person reads them: `30s`, `5m 30s`, `1h 30m`, `2d 3h`. At most two units.
pub fn span_secs(s: u64) -> String {
    let two = |big: u64, bu: &str, small: u64, su: &str| match small {
        0 => format!("{big}{bu}"),
        _ => format!("{big}{bu} {small}{su}"),
    };
    match s {
        0..60 => format!("{s}s"),
        60..3600 => two(s / 60, "m", s % 60, "s"),
        3600..86_400 => two(s / 3600, "h", s % 3600 / 60, "m"),
        _ => two(s / 86_400, "d", s % 86_400 / 3600, "h"),
    }
}

/// Milliseconds as [`span_secs`] reads them; under a second, as `500ms`.
pub fn span(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        span_secs(ms / 1000)
    }
}

/// `ms` since the unix epoch as a UTC time, and how far it is from `now_ms`:
/// `2025-12-08 10:35:20 UTC, in 5m`.
pub fn when(ms: u64, now_ms: u64) -> String {
    let secs = ms / 1000;
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = civil(days as i64);
    let clock = format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    );
    if ms > now_ms {
        format!("{clock}, in {}", span_secs((ms - now_ms).div_ceil(1000)))
    } else {
        format!("{clock}, {} ago", span_secs((now_ms - ms) / 1000))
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
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Is stdout a terminal (so no place for binary)?
pub fn stdout_is_terminal() -> bool {
    std::io::IsTerminal::is_terminal(&std::io::stdout())
}

/// The one write to stdout.
pub fn render(fmt: Format, out: &Output) -> anyhow::Result<()> {
    let mut stdout = std::io::stdout().lock();
    match (out, fmt) {
        (Output::Raw(bytes), _) => stdout.write_all(bytes)?,
        (Output::Value(v), Format::Json) => {
            serde_json::to_writer_pretty(&mut stdout, v)?;
            writeln!(stdout)?;
        }
        (Output::Value(v), Format::Text) => write!(stdout, "{}", text(v))?,
    }
    Ok(stdout.flush()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn spans_and_dates() {
        assert_eq!(span_secs(30), "30s");
        assert_eq!(span_secs(330), "5m 30s");
        assert_eq!(span_secs(5400), "1h 30m");
        assert_eq!(span_secs(183_600), "2d 3h");
        assert_eq!(span(500), "500ms");
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(11_016), (2000, 2, 29));
        let at = 1_765_190_120_000;
        assert_eq!(when(at, at + 60_000), "2025-12-08 10:35:20 UTC, 1m ago");
        assert_eq!(when(at, at - 1), "2025-12-08 10:35:20 UTC, in 1s");
    }

    #[test]
    fn json_durations_are_ms_fields() {
        let v = readable(json!({
            "close_period": {"secs": 86_400, "nanos": 0},
            "relative_timeout": 300_000,
            "list": [{"secs": 1, "nanos": 0}],
        }));
        assert_eq!(
            v,
            json!({"close_period_ms": 86_400_000, "relative_timeout_ms": 300_000, "list": [1000]})
        );
    }

    #[test]
    fn text_is_the_json_walked_with_units() {
        let v = json!({
            "channel": {"tag": "@demo", "key": "consumer"},
            "quote": {"amount": 1_002_882, "relative_timeout_ms": 300_000, "index": 3},
            "carried": [{"step": "open", "amount": 10_000_000}, {"step": "close"}],
            "kept": [],
            "seen_at_ms": 0,
        });
        let t = text(&v);
        assert!(t.starts_with("carried:\n  - amount: 10.000000 ada\n    step: open\n  - step: close\nchannel:\n  key: consumer\n  tag: @demo\n"), "{t}");
        assert!(
            t.contains("quote:\n  amount: 1.002882 ada\n  index: 3\n  relative_timeout: 5m\n"),
            "{t}"
        );
        assert!(t.contains("kept: none\n"), "{t}");
        assert!(t.contains("seen_at: 1970-01-01 00:00:00 UTC, "), "{t}");
    }
}
