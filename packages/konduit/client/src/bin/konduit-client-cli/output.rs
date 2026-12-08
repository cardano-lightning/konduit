//! What a command reports, and how it is written.
//!
//! Every command returns one [`Report`]; `main` hands it to [`render`], the only place anything
//! is written to stdout. Failures never get here: they exit non-zero with the message on stderr
//! and nothing on stdout. Prompts, notices and warnings go to stderr whatever the format.

use konduit_core::Lock;
use konduit_l2_dto::{commit, quote};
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
    /// A payment, and the squash that settled it.
    Paid {
        quote: quote::Response,
        outcome: commit::Response,
        squashed: Vec<Lock>,
    },
    Squashed {
        squashed: Vec<Lock>,
    },
    Tx {
        tx_id: String,
    },
    /// `status`: see [`crate::status`] for the contract.
    Status(Box<crate::status::Status>),
    /// Anything else, as it is serialised.
    Doc(Value),
    /// Bytes written as they are, whatever the format (`state dump`).
    #[serde(skip)]
    Raw(Vec<u8>),
}

/// Lovelace as ada, to the lovelace: `8.994677 ada` (D7: text shows ada; json keeps lovelace).
pub fn ada(lovelace: u64) -> String {
    format!("{}.{:06} ada", lovelace / 1_000_000, lovelace % 1_000_000)
}

fn pretty(v: &impl Serialize) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|e| format!("<unprintable: {e}>"))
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
                quote,
                outcome,
                squashed,
            } => format!(
                "quoted {} lovelace (fee {}), cheque index {}\noutcome: {}\n{}",
                quote.amount,
                quote.fee,
                quote.index,
                serde_json::to_string(outcome).unwrap_or_default(),
                locks(squashed)
            ),
            Report::Squashed { squashed } => locks(squashed),
            Report::Tx { tx_id } => format!("submitted {tx_id}"),
            Report::Status(status) => status.text(),
            Report::Doc(v) => pretty(v),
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
        Format::Json => serde_json::to_writer_pretty(&mut out, x)?,
        Format::Text => write!(out, "{}", x.text())?,
    }
    writeln!(out)?;
    Ok(())
}
