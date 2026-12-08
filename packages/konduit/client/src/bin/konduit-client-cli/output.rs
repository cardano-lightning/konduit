//! What a command reports, and how it is written.
//!
//! Every command returns one [`Report`]; `main` hands it to [`render`], the only place anything
//! is written to stdout. Failures never get here: they exit non-zero with one line on stderr
//! and nothing on stdout. Prompts, notices and warnings go to stderr whatever the format.
//!
//! Json keeps lovelace and the library's shapes, with one exception: a duration (serde's
//! `{secs, nanos}`) is written as integer milliseconds, its field renamed `<name>_ms`, as
//! `status` writes its times; `relative_timeout` (ms already) becomes `relative_timeout_ms`.
//! See [`readable`]. Text shows ada (D7) and durations as `30s`, `5m`, `1h 30m`.

use konduit_core::Lock;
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

/// How a thing reads to a person.
pub trait Text {
    fn text(&self) -> String;

    /// Bytes to write as they are, in place of any format.
    fn raw(&self) -> Option<&[u8]> {
        None
    }
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Report {
    /// The signing keys' verification keys, by name, and the wallet's key and address (if the
    /// config names a network).
    Info {
        keys: BTreeMap<String, String>,
        wallet_key: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        wallet_address: Option<String>,
    },
    /// A payment, and the squash that settled it. `null_squash`: the null squash was sent
    /// first (the adaptor had none from us) and accepted.
    Paid {
        null_squash: bool,
        quote: quote::Response,
        outcome: commit::Response,
        squashed: Vec<Lock>,
    },
    /// `l2 squash`. `null_squash`: the null squash it sends was accepted (the adaptor had
    /// none from us); else it changed nothing, and `squashed` is what was squashed.
    Squashed {
        null_squash: bool,
        squashed: Vec<Lock>,
    },
    Tx {
        tx_id: String,
    },
    /// One adaptor's `/info`.
    Adaptor(Box<Named>),
    /// Several adaptors' `/info`, by name.
    Adaptors(BTreeMap<String, info::Response>),
    /// `status`: see [`crate::status`] for the contract.
    Status(Box<crate::status::Status>),
    /// Anything else, as it is serialised.
    Doc(Value),
    /// Bytes written as they are, whatever the format (`state dump`).
    #[serde(skip)]
    Raw(Vec<u8>),
}

/// An adaptor's `/info`, with the name and url it is configured under (text only: the json is
/// the info alone).
#[derive(Debug, Serialize)]
pub struct Named {
    #[serde(skip)]
    pub name: String,
    #[serde(skip)]
    pub url: String,
    #[serde(flatten)]
    pub info: info::Response,
}

/// Lovelace as ada, to the lovelace: `8.994677 ada` (D7: text shows ada; json keeps lovelace).
pub fn ada(lovelace: u64) -> String {
    format!("{}.{:06} ada", lovelace / 1_000_000, lovelace % 1_000_000)
}

/// Seconds as a person reads them: `30s`, `5m`, `5m 30s`, `1h`, `1h 30m`, `2d 3h`. At most
/// two units; the smaller dropped past an hour.
pub fn span_secs(s: u64) -> String {
    let two = |big: u64, bu: &str, small: u64, su: &str| {
        if small == 0 {
            format!("{big}{bu}")
        } else {
            format!("{big}{bu} {small}{su}")
        }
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

/// `ms` since the unix epoch as a UTC time: `2025-12-08 10:35:20 UTC`.
pub fn utc(ms: u64) -> String {
    let secs = ms / 1000;
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = civil(days as i64);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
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

/// Fields that are milliseconds already, but don't say so.
const MS_FIELDS: &[&str] = &["relative_timeout"];

/// A duration as serde writes one (`{secs, nanos}`), in milliseconds.
fn duration_ms(v: &Value) -> Option<u64> {
    let o = v.as_object()?;
    if o.len() != 2 {
        return None;
    }
    let secs = o.get("secs")?.as_u64()?;
    let nanos = o.get("nanos")?.as_u64()?;
    Some(secs.saturating_mul(1000).saturating_add(nanos / 1_000_000))
}

#[derive(Clone, Copy)]
enum Mode {
    Json,
    Text,
}

/// Past this, a duration is a time since the epoch, not a span (text only): ten years.
const EPOCH_FLOOR_MS: u64 = 10 * 365 * 86_400 * 1000;

fn shown(ms: u64, mode: Mode) -> Value {
    match mode {
        Mode::Json => ms.into(),
        Mode::Text if ms >= EPOCH_FLOOR_MS => utc(ms).into(),
        Mode::Text => span(ms).into(),
    }
}

fn rewrite(v: Value, mode: Mode) -> Value {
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
                    match (ms, mode) {
                        (Some(ms), Mode::Json) if !k.ends_with("_ms") => {
                            (format!("{k}_ms"), shown(ms, mode))
                        }
                        (Some(ms), _) => (k, shown(ms, mode)),
                        (None, _) => (k, rewrite(v, mode)),
                    }
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|v| match duration_ms(&v) {
                    Some(ms) => shown(ms, mode),
                    None => rewrite(v, mode),
                })
                .collect(),
        ),
        other => other,
    }
}

/// Json as written to stdout: every duration as integer ms, its field `<name>_ms` (in an
/// array, just the number); `relative_timeout` as `relative_timeout_ms`.
pub fn readable(v: Value) -> Value {
    rewrite(v, Mode::Json)
}

/// As [`readable`], for a person: durations as `5m`, times since the epoch as UTC.
fn readable_text(v: Value) -> Value {
    rewrite(v, Mode::Text)
}

fn pretty(v: &impl Serialize) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|e| format!("<unprintable: {e}>"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The null squash, sent and accepted (the adaptor had none from us).
const NULL_SQUASH_ACCEPTED: &str = "null squash accepted";
/// `l2 squash` with nothing to do.
const NOTHING_TO_SQUASH: &str = "nothing to squash";

/// What `l2 squash` did: accepted a null squash, squashed cheques, or nothing.
fn squash_text(null_squash: bool, squashed: &[Lock]) -> String {
    match (null_squash, squashed.is_empty()) {
        (true, true) => NULL_SQUASH_ACCEPTED.to_string(),
        (true, false) => format!("{NULL_SQUASH_ACCEPTED}\n{}", locks(squashed)),
        (false, true) => NOTHING_TO_SQUASH.to_string(),
        (false, false) => locks(squashed),
    }
}

fn locks(squashed: &[Lock]) -> String {
    if squashed.is_empty() {
        "nothing squashed".to_string()
    } else {
        let hex: Vec<String> = squashed
            .iter()
            .map(|l| serde_json::to_value(l).map_or_else(|_| "?".into(), |v| v.to_string()))
            .collect();
        format!("squashed {} cheque(s): {}", squashed.len(), hex.join(", "))
    }
}

fn adaptor_text(name: &str, url: Option<&str>, info: &info::Response) -> String {
    let tos = &info.tos;
    let params = &info.channel_parameters;
    let rails = if tos.rails.is_empty() {
        "none".to_string()
    } else {
        tos.rails.join(", ")
    };
    let url = url.map_or(String::new(), |u| format!(" ({u})"));
    [
        format!("adaptor {name}{url}"),
        format!("  key           {}", params.adaptor_key),
        format!("  rails         {rails}"),
        format!("  flat fee      {}", ada(tos.flat_fee)),
        format!("  time margin   {}", span(u64::from(tos.time_margin))),
        format!("  close period  {}", span(u64::from(params.close_period))),
        format!("  tag length    up to {} bytes", params.tag_length),
        format!("  host address  {}", info.tx_help.host_address),
        format!("  validator     {}", hex(&info.tx_help.validator)),
    ]
    .join("\n")
}

fn outcome_text(outcome: &commit::Response) -> String {
    match outcome {
        commit::Response::Success(secret) => format!("paid: secret {}", hex(&secret.0)),
        commit::Response::Pending => "pending: resolves by squash".to_string(),
    }
}

/// A quote as a person reads it.
pub fn quote_text(quote: &quote::Response) -> String {
    format!(
        "{} (fee {}), cheque index {}, timeout {}",
        ada(quote.amount),
        ada(quote.fee),
        quote.index,
        span(quote.relative_timeout)
    )
}

impl Text for Report {
    fn text(&self) -> String {
        match self {
            Report::Info {
                keys,
                wallet_key,
                wallet_address,
            } => {
                let mut lines: Vec<String> = keys
                    .iter()
                    .map(|(name, vk)| format!("key {name}: {vk}"))
                    .collect();
                lines.push(format!("wallet: {wallet_key}"));
                if let Some(address) = wallet_address {
                    lines.push(format!("wallet address: {address}"));
                }
                lines.join("\n")
            }
            Report::Paid {
                null_squash,
                quote,
                outcome,
                squashed,
            } => format!(
                "{}quoted {}\n{}\n{}",
                if *null_squash {
                    format!("{NULL_SQUASH_ACCEPTED}\n")
                } else {
                    String::new()
                },
                quote_text(quote),
                outcome_text(outcome),
                locks(squashed)
            ),
            Report::Squashed {
                null_squash,
                squashed,
            } => squash_text(*null_squash, squashed),
            Report::Tx { tx_id } => format!("submitted {tx_id}"),
            Report::Adaptor(named) => adaptor_text(&named.name, Some(&named.url), &named.info),
            Report::Adaptors(infos) if infos.is_empty() => "no adaptor answered".to_string(),
            Report::Adaptors(infos) => infos
                .iter()
                .map(|(name, info)| adaptor_text(name, None, info))
                .collect::<Vec<_>>()
                .join("\n\n"),
            Report::Status(status) => status.text(),
            Report::Doc(v) => pretty(&readable_text(v.clone())),
            Report::Raw(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        }
    }

    fn raw(&self) -> Option<&[u8]> {
        match self {
            Report::Raw(bytes) => Some(bytes),
            _ => None,
        }
    }
}

/// Is stdout a terminal (so no place for binary)?
pub fn stdout_is_terminal() -> bool {
    std::io::IsTerminal::is_terminal(&std::io::stdout())
}

/// The one write to stdout.
pub fn render<T: Serialize + Text>(fmt: Format, x: &T) -> anyhow::Result<()> {
    let mut out = std::io::stdout().lock();
    if let Some(bytes) = x.raw() {
        out.write_all(bytes)?;
        return Ok(out.flush()?);
    }
    match fmt {
        Format::Json => {
            serde_json::to_writer_pretty(&mut out, &readable(serde_json::to_value(x)?))?
        }
        Format::Text => write!(out, "{}", x.text())?,
    }
    writeln!(out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn spans_read_in_at_most_two_units() {
        for (s, want) in [
            (0, "0s"),
            (30, "30s"),
            (300, "5m"),
            (330, "5m 30s"),
            (3600, "1h"),
            (5400, "1h 30m"),
            (5430, "1h 30m"),
            (86_400, "1d"),
            (183_600, "2d 3h"),
        ] {
            assert_eq!(span_secs(s), want);
        }
        assert_eq!(span(500), "500ms");
        assert_eq!(span(30_000), "30s");
    }

    #[test]
    fn dates_are_civil() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_430), (2025, 12, 8));
        assert_eq!(civil(11_016), (2000, 2, 29));
        assert_eq!(utc(1_765_190_120_000), "2025-12-08 10:35:20 UTC");
    }

    fn info() -> info::Response {
        info::Response {
            tos: info::TosInfo {
                flat_fee: 1_000,
                time_margin: konduit_core::Duration::from_secs(300),
                rails: vec!["cln".into(), "bln".into()],
            },
            channel_parameters: konduit_l2_dto::AdaptorChannelParameters {
                adaptor_key: konduit_core::VerifyingKey::from([7; 32]),
                close_period: konduit_core::Duration::from_secs(86_400),
                tag_length: 32,
            },
            tx_help: info::TxHelp {
                host_address: "addr_test1xyz".into(),
                validator: [0x42; 28],
            },
        }
    }

    fn named() -> Report {
        Report::Adaptor(Box::new(Named {
            name: "gateway".into(),
            url: "http://g".into(),
            info: info(),
        }))
    }

    fn quote() -> quote::Response {
        quote::Response {
            index: 3,
            amount: 1_001_441,
            relative_timeout: 300_000,
            fee: 1_441,
        }
    }

    /// The json contract for durations: integer ms, the field named `<name>_ms`; no
    /// `{secs, nanos}` anywhere.
    #[test]
    fn json_durations_are_ms_fields() {
        let v = readable(serde_json::to_value(named()).unwrap());
        assert_eq!(v["tos"]["time_margin_ms"], 300_000);
        assert_eq!(v["channel_parameters"]["close_period_ms"], 86_400_000);
        assert!(v["tos"].get("time_margin").is_none());
        assert!(v.get("name").is_none() && v.get("url").is_none(), "{v}");
        assert!(!v.to_string().contains("nanos"), "{v}");

        let v = readable(serde_json::to_value(quote()).unwrap());
        assert_eq!(
            v,
            json!({"index": 3, "amount": 1_001_441, "relative_timeout_ms": 300_000, "fee": 1_441})
        );

        // In arrays, nested, and already `_ms`: just the number. Not a duration: untouched.
        let d = json!({"secs": 1, "nanos": 500_000_000});
        let v = readable(json!({"a": [d.clone()], "b": {"at_ms": d}, "c": {"secs": 1}}));
        assert_eq!(
            v,
            json!({"a": [1_500], "b": {"at_ms": 1_500}, "c": {"secs": 1}})
        );
    }

    #[test]
    fn a_null_squash_reads_as_accepted_not_as_nothing() {
        let squashed = |null_squash, squashed| Report::Squashed {
            null_squash,
            squashed,
        };
        assert_eq!(squashed(true, vec![]).text(), "null squash accepted");
        assert_eq!(squashed(false, vec![]).text(), "nothing to squash");
        assert!(
            squashed(false, vec![Lock([1; 32])])
                .text()
                .starts_with("squashed 1 cheque(s): ")
        );
        assert_eq!(
            serde_json::to_value(squashed(true, vec![])).unwrap(),
            json!({"null_squash": true, "squashed": []})
        );
    }

    #[test]
    fn text_shows_ada_and_spans() {
        let text = named().text();
        for want in [
            "adaptor gateway (http://g)",
            "flat fee      0.001000 ada",
            "time margin   5m",
            "close period  1d",
            "rails         cln, bln",
        ] {
            assert!(text.contains(want), "missing {want:?} in:\n{text}");
        }
        let paid = |null_squash| Report::Paid {
            null_squash,
            quote: quote(),
            outcome: commit::Response::Pending,
            squashed: vec![],
        };
        assert_eq!(
            paid(false).text(),
            "quoted 1.001441 ada (fee 0.001441 ada), cheque index 3, timeout 5m\npending: resolves by squash\nnothing squashed"
        );
        assert!(
            paid(true)
                .text()
                .starts_with("null squash accepted\nquoted "),
            "{}",
            paid(true).text()
        );
        let v = readable(serde_json::to_value(paid(true)).unwrap());
        assert_eq!(v["null_squash"], true);
        // A doc: durations as spans, times since the epoch as UTC.
        let doc = Report::Doc(json!({
            "close_period": {"secs": 60, "nanos": 0},
            "at": {"secs": 1_765_190_120u64, "nanos": 0},
        }));
        let text = doc.text();
        assert!(text.contains("\"close_period\": \"1m\""), "{text}");
        assert!(text.contains("2025-12-08 10:35:20 UTC"), "{text}");
    }
}
