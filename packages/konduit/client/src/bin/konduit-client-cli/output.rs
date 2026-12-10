//! What each command returns, and the one place it is written.
//!
//! A command returns a typed value; [`Output::of`] turns it into json once, with durations as
//! integer ms (`<name>_ms`, [`readable`]); [`render`] writes that json, or its text. The text
//! is one generic walk of the same value ([`text`]), so there is no second wording to keep:
//! keys as written, lovelace fields ([`ADA`]) in ada, `*_at_ms`, `after_ms` and `before_ms` (a
//! deadline) as UTC times, other `*_ms` as spans, and a variant with no fields by its name. The
//! one exception is `state dump`, which writes the file's bytes ([`Output::Raw`]).

use konduit_client::l2::SquashOutcome;
use konduit_client::view::{ChannelRef, Entry};
use konduit_l2_dto::info;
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

/// `l1 open|add|close|elapse|end|expire`: queued, nothing signed or submitted.
#[derive(Debug, Serialize)]
pub struct Queued {
    pub queued: Entry,
}

/// `l2 squash`.
#[derive(Debug, Serialize)]
pub struct Squashed {
    pub channel: ChannelRef,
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
    walk(&mut out, &steps_lowercase(v.clone()), 0, now_ms());
    out
}

/// Every `can` list's steps by their lowercase names (`elapse`), as the CLI names them; json
/// keeps the variant names.
fn steps_lowercase(v: Value) -> Value {
    let step = |item: Value| match item {
        Value::String(s) => Value::String(s.to_lowercase()),
        Value::Object(o) if o.len() == 1 => {
            Value::Object(o.into_iter().map(|(k, v)| (k.to_lowercase(), v)).collect())
        }
        other => other,
    };
    match v {
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(k, v)| match (k.as_str(), v) {
                    ("can", Value::Array(items)) => {
                        (k, Value::Array(items.into_iter().map(step).collect()))
                    }
                    (_, v) => (k, steps_lowercase(v)),
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(steps_lowercase).collect()),
        other => other,
    }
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
                // A variant with no fields to show (`{"End": {}}`): its name.
                let bare = item.as_object().and_then(|o| match o.iter().next() {
                    Some((name, Value::Object(f))) if o.len() == 1 && f.is_empty() => Some(name),
                    _ => None,
                });
                if let Some(name) = bare {
                    out.push_str(&format!("{pad}- {name}\n"));
                } else if is_leaf(item) {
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
        (Some(ms), Some(k)) if k.ends_with("_at") || k == "after" || k == "before" => {
            (k, when(ms, now))
        }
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

    mod status {
        use super::super::{readable, text};
        use konduit_client::{
            status::*,
            view::{ChannelRef, Step},
        };
        use konduit_core::{Duration, Keytag};
        use konduit_tx2::step::{Can, Want};
        use std::collections::BTreeMap;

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
                        can: vec![Can::Elapse {
                            after: Duration::from_millis(NOW + 90_000),
                        }],
                        queued: Some(Step::Want(Want::Elapse)),
                        ..Channel::opening(at(0xaa, "@smoke", "gateway"))
                    },
                    Channel {
                        in_flight: Some("ab12".into()),
                        ..Channel::opening(at(0xbb, "@shop", "merchant"))
                    },
                ],
            }
        }

        /// The output contract: these keys, these spellings, lovelace and ms as integers, and
        /// nothing null.
        #[test]
        fn the_json_is_the_documented_shape() {
            let v = readable(serde_json::to_value(sample()).unwrap());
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
            let v = readable(serde_json::json!({ "can": can }));
            let text = text(&v);
            let lines: Vec<&str> = text.lines().collect();
            assert_eq!(lines[..3], ["can:", "  - close", "  - end"]);
            assert_eq!(lines[3], "  - expire:");
            assert!(
                lines[4].starts_with("      after: 2025-12-08 10:33"),
                "{text}"
            );
        }
    }
}
