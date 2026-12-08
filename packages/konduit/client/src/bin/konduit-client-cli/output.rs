//! What each command returns, and the one place it is written.
//!
//! Every command returns one [`Output`]; `main` hands it to [`render`], the only write to
//! stdout. Json is the type's `Serialize`, text its `Display`. Failures never get here.
//!
//! Named exceptions: json durations are rewritten as integer ms, fields renamed `<name>_ms`
//! ([`readable`], T10, until the backlog fixes `Duration` at the type); `state dump` writes the
//! file's bytes ([`Output::Raw`]), whatever `--fmt`. Text shows ada (D7), spans as `5m`.

use crate::{resolve::ChannelRef, status::Status};
use konduit_client::l2::SquashOutcome;

use konduit_l2_dto::{commit, info, quote};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fmt::{self, Display, Formatter},
    io::Write,
    path::PathBuf,
};

#[derive(Debug, Clone, Copy, Default, clap::ValueEnum)]
pub enum Format {
    /// One pretty-printed JSON document: for `jq` and scripts.
    #[default]
    Json,
    /// For a person.
    Text,
}

/// One per command.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Output {
    Wrote(Wrote),
    AdaptorList(AdaptorList),
    Added(Added),
    Removed(Removed),
    Infos(Infos),
    Info(Info),
    Status(Box<Status>),
    Selected(Selected),
    Pruned(Pruned),
    Queued(Queued),
    QueueView(QueueView),
    Unqueued(Unqueued),
    Submitted(Submitted),
    Quoted(Quoted),
    Squashed(Squashed),
    Paid(Box<Paid>),
    /// Bytes written as they are, whatever the format (`state dump`).
    #[serde(skip)]
    Raw(Vec<u8>),
}

/// `init`.
#[derive(Debug, Serialize)]
pub struct Wrote {
    pub wrote: PathBuf,
}

/// `adaptor list`: name → url.
#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct AdaptorList(pub BTreeMap<String, String>);

/// `adaptor add`.
#[derive(Debug, Serialize)]
pub struct Added {
    pub added: String,
    pub url: String,
}

/// `adaptor del`.
#[derive(Debug, Serialize)]
pub struct Removed {
    pub removed: String,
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

/// `select`.
#[derive(Debug, Serialize)]
pub struct Selected {
    pub keytag: String,
    pub selected: String,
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

/// What `l1 submit` is about to send, and what stays queued: the offer its prompt shows.
#[derive(Debug)]
pub struct Preview {
    pub carried: Vec<QueueEntry>,
    pub kept: Vec<Held>,
}

impl Display for Preview {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        for e in &self.carried {
            writeln!(f, "{}", e.channel)?;
            line(f, "send", entry_text(e))?;
        }
        held_text(f, &self.kept)
    }
}

/// How an L1 tx was put together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// `l1 submit`: from the queue.
    Submit,
    /// `l1 tx`: staged by hand.
    Staged,
}

/// Any L1 tx, submitted (not yet landed).
#[derive(Debug, Serialize)]
pub struct Submitted {
    pub action: Action,
    pub txid: String,
    /// Ours it touches.
    pub channels: Vec<ChannelRef>,
    /// What it carried from the queue (`l1 submit`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub carried: Vec<QueueEntry>,
    /// What stays queued, and why (`l1 submit`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<Held>,
}

fn entry_text(e: &QueueEntry) -> String {
    match e.amount {
        Some(amount) => format!("{} {}", e.step, ada(amount)),
        None => e.step.to_string(),
    }
}

fn held_text(f: &mut Formatter<'_>, held: &[Held]) -> fmt::Result {
    for h in held {
        writeln!(f, "{}", h.channel)?;
        line(f, "kept", format!("{}: {}", h.step, h.why))?;
    }
    Ok(())
}

/// `l2 quote`: the adaptor's quote, as it gave it.
#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct Quoted(pub quote::Response);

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

/// `l2 cln`, `l2 bln`: what we asked, the quote, what came of the commit, and the squash after.
#[derive(Debug, Serialize)]
pub struct Paid {
    pub channel: ChannelRef,
    pub ask: Ask,
    pub quote: quote::Response,
    pub outcome: commit::Response,
    pub squash: SquashOutcome,
}

// ---- text ---------------------------------------------------------------

/// Lovelace as ada, to the lovelace: `8.994677 ada` (D7: text shows ada; json keeps lovelace).
pub fn ada(lovelace: u64) -> String {
    format!("{} ada", ada_bare(lovelace))
}

fn ada_bare(lovelace: u64) -> String {
    format!("{}.{:06}", lovelace / 1_000_000, lovelace % 1_000_000)
}

/// Msat as a person reads an invoice's amount: whole sat, else msat.
fn sat(msat: u64) -> String {
    if msat.is_multiple_of(1000) {
        format!("{} sat", msat / 1000)
    } else {
        format!("{msat} msat")
    }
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

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Hex shortened to be recognised, not copied: `9f3a12a0b4c1…`.
pub fn short(hex: &str, n: usize) -> String {
    if hex.len() <= n {
        hex.to_string()
    } else {
        format!("{}…", &hex[..n])
    }
}

/// One exchange in a block: a label column 7 wide, as `status` lays out a channel.
fn line(f: &mut Formatter<'_>, label: &str, rest: impl Display) -> fmt::Result {
    writeln!(f, "  {label:<6} {rest}")
}

/// A squash exchange, as its line reads.
pub fn squash_text(outcome: &SquashOutcome) -> String {
    match outcome {
        SquashOutcome::Unchanged => "nothing to squash".to_string(),
        SquashOutcome::Squashed {
            index,
            amount,
            locks,
        } if locks.is_empty() => format!("{} at index {index}", ada(*amount)),
        SquashOutcome::Squashed {
            index,
            amount,
            locks,
        } => format!(
            "{} at index {index} ({} squashed: {})",
            ada(*amount),
            cheques(locks.len()),
            locks
                .iter()
                .map(|l| short(&hex(&l.0), 12))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn cheques(n: usize) -> String {
    if n == 1 {
        "1 cheque".to_string()
    } else {
        format!("{n} cheques")
    }
}

/// A quote as a person reads it: the total, what it is made of, its terms.
pub fn quote_text(quote: &quote::Response) -> String {
    format!(
        "{} = {} + fee {}, timeout {}, cheque index {}",
        ada(quote.amount),
        ada_bare(quote.amount.saturating_sub(quote.fee)),
        ada_bare(quote.fee),
        span(quote.relative_timeout),
        quote.index
    )
}

impl Display for Ask {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Ask::Cln {
                payee,
                payee_key,
                amount,
            } => write!(
                f,
                "{} to payee {} via cln (invoice from {payee})",
                ada(*amount),
                short(payee_key, 6)
            ),
            Ask::Bln {
                invoice_msat,
                amount,
            } => write!(
                f,
                "invoice {} via bln, for {}",
                sat(*invoice_msat),
                ada(*amount)
            ),
        }
    }
}

/// What a prompt to pay shows first: the adaptor's offer.
pub fn offer(adaptor: &str, ask: &Ask, quote: &quote::Response) -> String {
    format!(
        "{adaptor} quotes {} ({} + fee {}, timeout {}) to pay {ask}.",
        ada(quote.amount),
        ada_bare(quote.amount.saturating_sub(quote.fee)),
        ada_bare(quote.fee),
        span(quote.relative_timeout)
    )
}

fn adaptor_text(
    f: &mut Formatter<'_>,
    name: &str,
    url: &str,
    info: &info::Response,
) -> fmt::Result {
    let tos = &info.tos;
    let params = &info.channel_parameters;
    let rails = if tos.rails.is_empty() {
        "none".to_string()
    } else {
        tos.rails.join(", ")
    };
    writeln!(f, "adaptor {name} ({url})")?;
    writeln!(f, "  key           {}", params.adaptor_key)?;
    writeln!(f, "  rails         {rails}")?;
    writeln!(f, "  flat fee      {}", ada(tos.flat_fee))?;
    writeln!(f, "  time margin   {}", span(u64::from(tos.time_margin)))?;
    writeln!(
        f,
        "  close period  {}",
        span(u64::from(params.close_period))
    )?;
    writeln!(f, "  tag length    up to {} bytes", params.tag_length)?;
    writeln!(f, "  host address  {}", info.tx_help.host_address)?;
    writeln!(f, "  validator     {}", hex(&info.tx_help.validator))
}

impl Display for Output {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Output::Wrote(w) => writeln!(f, "wrote {}", w.wrote.display()),
            Output::AdaptorList(AdaptorList(urls)) => {
                if urls.is_empty() {
                    return writeln!(f, "no adaptors configured");
                }
                let width = urls.keys().map(String::len).max().unwrap_or(0);
                for (name, url) in urls {
                    writeln!(f, "{name:<width$}  {url}")?;
                }
                Ok(())
            }
            Output::Added(a) => writeln!(f, "added adaptor {}: {}", a.added, a.url),
            Output::Removed(r) => writeln!(f, "removed adaptor {}", r.removed),
            Output::Infos(infos) => {
                let mut first = true;
                for (name, a) in &infos.adaptors {
                    if !first {
                        writeln!(f)?;
                    }
                    first = false;
                    adaptor_text(f, name, &a.url, &a.info)?;
                }
                for (name, why) in &infos.unreachable {
                    if !first {
                        writeln!(f)?;
                    }
                    first = false;
                    writeln!(f, "adaptor {name}: {why}")?;
                }
                if first {
                    writeln!(f, "no adaptors configured")?;
                }
                Ok(())
            }
            Output::Info(info) => {
                for (name, vk) in &info.keys {
                    writeln!(f, "{:<15} {vk}", format!("key {name}"))?;
                }
                writeln!(f, "{:<15} {}", "wallet key", info.wallet_key)?;
                if let Some(address) = &info.wallet_address {
                    writeln!(f, "{:<15} {address}", "wallet address")?;
                }
                Ok(())
            }
            Output::Status(status) => write!(f, "{status}"),
            Output::Selected(s) => writeln!(f, "channel {} now uses {}", s.keytag, s.selected),
            Output::Pruned(p) => writeln!(f, "dropped {} history entries", p.dropped),
            Output::Queued(q) => {
                writeln!(f, "{}", q.queued.channel)?;
                line(f, "queued", entry_text(&q.queued))
            }
            Output::QueueView(v) => {
                if v.queued.is_empty() && v.in_flight.is_empty() {
                    return writeln!(f, "nothing queued");
                }
                for e in &v.queued {
                    writeln!(f, "{}", e.channel)?;
                    line(f, "queued", entry_text(e))?;
                }
                for tx in &v.in_flight {
                    for e in &tx.carried {
                        writeln!(f, "{}", e.channel)?;
                        line(
                            f,
                            "sent",
                            format!("{}, tx {} (not yet seen landing)", entry_text(e), tx.txid),
                        )?;
                    }
                }
                Ok(())
            }
            Output::Unqueued(u) => {
                if u.dropped.is_empty() && u.forgot.is_empty() {
                    return writeln!(f, "nothing to drop");
                }
                for e in &u.dropped {
                    writeln!(f, "{}", e.channel)?;
                    line(f, "dropped", entry_text(e))?;
                }
                for txid in &u.forgot {
                    writeln!(f, "forgot tx {txid}")?;
                }
                Ok(())
            }
            Output::Submitted(s) => {
                let what = format!("submitted, tx {}", s.txid);
                match s.action {
                    Action::Submit => {
                        for e in &s.carried {
                            writeln!(f, "{}", e.channel)?;
                            line(
                                f,
                                e.step,
                                format!(
                                    "{}{what}",
                                    e.amount.map(|a| format!("{} ", ada(a))).unwrap_or_default()
                                ),
                            )?;
                        }
                    }
                    Action::Staged if s.channels.is_empty() => writeln!(f, "tx {what}")?,
                    Action::Staged => {
                        for channel in &s.channels {
                            writeln!(f, "{channel}")?;
                            line(f, "tx", &what)?;
                        }
                    }
                }
                held_text(f, &s.kept)
            }
            Output::Quoted(Quoted(quote)) => writeln!(f, "quote {}", quote_text(quote)),
            Output::Squashed(s) => {
                writeln!(f, "{}", s.channel)?;
                line(f, "squash", squash_text(&s.squash))
            }
            Output::Paid(p) => {
                writeln!(f, "{}", p.channel)?;
                line(f, "ask", &p.ask)?;
                line(f, "quote", quote_text(&p.quote))?;
                match &p.outcome {
                    commit::Response::Success(secret) => {
                        line(f, "paid", format!("secret {}", hex(&secret.0)))?
                    }
                    commit::Response::Pending => {
                        line(f, "pending", "the adaptor resolves it by squash")?
                    }
                }
                line(f, "squash", squash_text(&p.squash))
            }
            Output::Raw(bytes) => f.write_str(&String::from_utf8_lossy(bytes)),
        }
    }
}

// ---- json ---------------------------------------------------------------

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

/// Json as written to stdout: every duration as integer ms, its field `<name>_ms` (in an
/// array, just the number); `relative_timeout` as `relative_timeout_ms`.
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
                .map(|v| match duration_ms(&v) {
                    Some(ms) => ms.into(),
                    None => readable(v),
                })
                .collect(),
        ),
        other => other,
    }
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
        (_, Format::Json) => {
            serde_json::to_writer_pretty(&mut stdout, &readable(serde_json::to_value(out)?))?;
            writeln!(stdout)?;
        }
        (_, Format::Text) => write!(stdout, "{out}")?,
    }
    Ok(stdout.flush()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use konduit_core::Lock;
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

    fn infos() -> Output {
        Output::Infos(Infos {
            adaptors: BTreeMap::from([(
                "gateway".to_string(),
                AdaptorInfo {
                    url: "http://g".into(),
                    info: info(),
                },
            )]),
            unreachable: BTreeMap::from([("merchant".to_string(), "unreachable (refused)".into())]),
        })
    }

    fn quote() -> quote::Response {
        quote::Response {
            index: 3,
            amount: 1_001_441,
            relative_timeout: 300_000,
            fee: 1_441,
        }
    }

    fn channel() -> ChannelRef {
        ChannelRef {
            keytag: "ab".repeat(33),
            tag: "@demo".into(),
            key: "consumer".into(),
            adaptor: "gateway".into(),
        }
    }

    fn json(out: &Output) -> Value {
        readable(serde_json::to_value(out).unwrap())
    }

    /// The json contract for durations: integer ms, the field named `<name>_ms`; no
    /// `{secs, nanos}` anywhere.
    #[test]
    fn json_durations_are_ms_fields() {
        let v = json(&infos());
        let g = &v["adaptors"]["gateway"];
        assert_eq!(g["tos"]["time_margin_ms"], 300_000);
        assert_eq!(g["channel_parameters"]["close_period_ms"], 86_400_000);
        assert_eq!(g["url"], "http://g");
        assert_eq!(v["unreachable"]["merchant"], "unreachable (refused)");
        assert!(!v.to_string().contains("nanos"), "{v}");

        assert_eq!(
            json(&Output::Quoted(Quoted(quote()))),
            json!({"index": 3, "amount": 1_001_441, "relative_timeout_ms": 300_000, "fee": 1_441})
        );

        let d = json!({"secs": 1, "nanos": 500_000_000});
        let v = readable(json!({"a": [d.clone()], "b": {"at_ms": d}, "c": {"secs": 1}}));
        assert_eq!(
            v,
            json!({"a": [1_500], "b": {"at_ms": 1_500}, "c": {"secs": 1}})
        );
    }

    #[test]
    fn a_squash_reads_the_same_null_or_not() {
        let null = SquashOutcome::Squashed {
            index: 0,
            amount: 0,
            locks: vec![],
        };
        assert_eq!(squash_text(&null), "0.000000 ada at index 0");
        assert_eq!(squash_text(&SquashOutcome::Unchanged), "nothing to squash");
        let two = SquashOutcome::Squashed {
            index: 4,
            amount: 1_007_323,
            locks: vec![Lock([0x9f; 32]), Lock([0x0b; 32])],
        };
        assert_eq!(
            squash_text(&two),
            "1.007323 ada at index 4 (2 cheques squashed: 9f9f9f9f9f9f…, 0b0b0b0b0b0b…)"
        );
        let out = Output::Squashed(Squashed {
            channel: channel(),
            squash: null,
        });
        assert_eq!(
            json(&out)["squash"],
            json!({"kind": "squashed", "index": 0, "amount": 0, "locks": []})
        );
        assert_eq!(
            out.to_string(),
            "channel @demo (key consumer, adaptor gateway)\n  squash 0.000000 ada at index 0\n"
        );
    }

    #[test]
    fn a_payment_reads_as_its_exchanges() {
        let paid = Output::Paid(Box::new(Paid {
            channel: channel(),
            ask: Ask::Bln {
                invoice_msat: 300_000,
                amount: 1_000_000,
            },
            quote: quote(),
            outcome: commit::Response::Pending,
            squash: SquashOutcome::Unchanged,
        }));
        assert_eq!(
            paid.to_string(),
            "channel @demo (key consumer, adaptor gateway)\n\
             \x20 ask    invoice 300 sat via bln, for 1.000000 ada\n\
             \x20 quote  1.001441 ada = 1.000000 + fee 0.001441, timeout 5m, cheque index 3\n\
             \x20 pending the adaptor resolves it by squash\n\
             \x20 squash nothing to squash\n"
        );
        let v = json(&paid);
        assert_eq!(
            v["ask"],
            json!({"rail": "bln", "invoice_msat": 300_000, "amount": 1_000_000})
        );
        assert_eq!(v["outcome"], "Pending");
        assert_eq!(v["quote"]["relative_timeout_ms"], 300_000);
        assert_eq!(v["channel"]["tag"], "@demo");

        let ask = Ask::Cln {
            payee: "http://m".into(),
            payee_key: "03ab12cd".into(),
            amount: 1_000,
        };
        assert_eq!(
            offer("gateway", &ask, &quote()),
            "gateway quotes 1.001441 ada (1.000000 + fee 0.001441, timeout 5m) to pay 0.001000 ada to payee 03ab12… via cln (invoice from http://m)."
        );
    }

    #[test]
    fn a_tx_names_what_and_which_channel() {
        let open = QueueEntry {
            channel: channel(),
            step: "open",
            amount: Some(10_000_000),
        };
        let out = Output::Submitted(Submitted {
            action: Action::Submit,
            txid: "aa".repeat(32),
            channels: vec![channel()],
            carried: vec![open],
            kept: vec![Held {
                channel: channel(),
                step: "elapse",
                why: "time bound infeasible: too early".into(),
            }],
        });
        assert_eq!(
            out.to_string(),
            format!(
                "channel @demo (key consumer, adaptor gateway)\n  open   10.000000 ada submitted, tx {}\n\
                 channel @demo (key consumer, adaptor gateway)\n  kept   elapse: time bound infeasible: too early\n",
                "aa".repeat(32)
            )
        );
        let v = json(&out);
        assert_eq!(v["action"], "submit");
        assert_eq!(v["carried"][0]["step"], "open");
        assert_eq!(v["carried"][0]["amount"], 10_000_000);
        assert_eq!(v["kept"][0]["step"], "elapse");
        assert_eq!(v["channels"][0]["key"], "consumer");
    }

    #[test]
    fn a_queued_step_says_queued() {
        let out = Output::Queued(Queued {
            queued: QueueEntry {
                channel: channel(),
                step: "close",
                amount: None,
            },
        });
        assert_eq!(
            out.to_string(),
            "channel @demo (key consumer, adaptor gateway)\n  queued close\n"
        );
        assert_eq!(json(&out)["queued"]["step"], "close");
        let empty = Output::QueueView(QueueView {
            queued: vec![],
            in_flight: vec![],
        });
        assert_eq!(empty.to_string(), "nothing queued\n");
    }

    #[test]
    fn text_shows_ada_and_spans() {
        let text = infos().to_string();
        for want in [
            "adaptor gateway (http://g)",
            "flat fee      0.001000 ada",
            "time margin   5m",
            "close period  1d",
            "rails         cln, bln",
            "adaptor merchant: unreachable (refused)",
        ] {
            assert!(text.contains(want), "missing {want:?} in:\n{text}");
        }
    }
}
