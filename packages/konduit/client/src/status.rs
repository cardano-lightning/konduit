//! A status report: the wallet, the named adaptors, and each of our channels on both layers.
//! What it is made of is gathered by [`crate::Ctx::status`]; this is its shape.
//!
//! Serialised (feature `serde`), it is a contract (amounts in lovelace, times in ms since the
//! unix epoch, once a caller has made durations readable):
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
//! Optional fields are left out, never null: `wallet.address` and `wallet.lovelace` (no wallet:
//! the chain isn't reached; or `wallet.error`), `wallet.error`, `adaptors.*.error`, `l1_error`,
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
//! is queued whenever; a submit takes it once the tx's validity window allows. `queued` is the
//! step (or open) waiting for a submit; `in_flight` the txid sent and not seen landing.

use crate::view::{ChannelRef, Step};
use konduit_tx2::step::Can;
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Status {
    pub wallet: Wallet,
    /// The named adaptors, by name.
    pub adaptors: BTreeMap<String, Adaptor>,
    pub l1_source: Source,
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub l1_error: Option<String>,
    pub channels: Vec<Channel>,
}

/// The wallet that pays for txs.
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Wallet {
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub address: Option<String>,
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub lovelace: Option<u64>,
    /// Why the address or balance is unknown, if there was a wallet to ask.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Adaptor {
    pub url: String,
    pub reachable: bool,
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub error: Option<String>,
}

/// Where the L1 side of the report comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Source {
    Chain,
    Cache,
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Channel {
    #[cfg_attr(feature = "serde", serde(flatten))]
    pub at: ChannelRef,
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub l1: Option<L1>,
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub l2: Option<L2>,
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub l2_status: Option<L2Status>,
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub l2_error: Option<String>,
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty"))]
    pub can: Vec<Can>,
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub queued: Option<Step>,
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub in_flight: Option<String>,
}

impl Channel {
    /// A channel not on chain yet, with nothing known of it but its name.
    pub fn opening(at: ChannelRef) -> Self {
        Self {
            at,
            l1: None,
            l2: None,
            l2_status: None,
            l2_error: None,
            can: vec![],
            queued: None,
            in_flight: None,
        }
    }
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct L1 {
    pub stage: String,
    pub amount: u64,
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct L2 {
    pub squash_amount: u64,
    pub squash_index: u64,
    /// Cheques out beyond the squash.
    pub held: u64,
    /// Only for an open channel, with L1 known too: see `Snapshot::spendable`.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub spendable: Option<u64>,
    pub seen_at_ms: u64,
}

/// Whether the channel's adaptor knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum L2Status {
    Fetched,
    NotSeen,
    NoSquash,
    AdaptorUnknown,
    AdaptorAmbiguous,
    AdaptorUnreachable,
    Failed,
}
