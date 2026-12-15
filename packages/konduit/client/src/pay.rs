//! A payment, rail by rail: what's asked for ([`Ask`]), what goes to the adaptor ([`Payment`]),
//! and what came of it ([`Paid`]). [`crate::Ctx::pay`] runs one.

use crate::{core::Duration, l2::SquashOutcome, view::ChannelRef};
use konduit_core::Lock;
use konduit_l2_dto::{commit, quote};

/// What we ask the adaptor to pay.
#[derive(Debug, Clone)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize),
    serde(tag = "rail", rename_all = "snake_case")
)]
pub enum Ask {
    /// `amount` (lovelace) to the payee at `payee`, whose key is `payee_key`.
    Cln {
        payee: String,
        payee_key: String,
        amount: u64,
    },
    /// The invoice's `invoice_msat`, for `amount` lovelace.
    Bln { invoice_msat: u64, amount: u64 },
}

/// What a payment sends: what's asked, the amount quoted, the cheque's lock, the rail's quote
/// and commit instructions, and when the invoice runs out (checked just before committing,
/// after however long the user took).
pub struct Payment {
    pub ask: Ask,
    pub rail: &'static str,
    pub amount: u64,
    pub lock: Lock,
    pub quote: Vec<u8>,
    pub commit: Vec<u8>,
    pub expires: Option<Duration>,
}

/// A payment made: what was asked, the quote, what came of the commit, and the squash after, or
/// why there was none (the payment stands either way: `outcome` says how).
#[derive(Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Paid {
    pub channel: ChannelRef,
    pub ask: Ask,
    pub quote: quote::Response,
    pub outcome: commit::Response,
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub squash: Option<SquashOutcome>,
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub squash_error: Option<String>,
}

/// Why a payment was refused before anything was sent.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error(transparent)]
    LockUsed(#[from] LockUsed),
    /// It ran out while the user was deciding.
    #[error("invoice has expired")]
    Expired,
    #[error("quoted debit {amount} lovelace exceeds the limit of {limit}")]
    OverBudget { amount: u64, limit: u64 },
}

/// The invoice's lock is already on a live cheque: one the channel's latest squash covers
/// (paid), or one on another channel. Found before quoting.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "invoice already {} on {on} at index {index}{}",
    if *squashed { "paid" } else { "committed" },
    if *squashed { "; get a new invoice" } else { ", not yet squashed" }
)]
pub struct LockUsed {
    /// The channel holding it, by its tag.
    pub on: String,
    pub index: u64,
    pub squashed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_used_lock_says_where() {
        assert_eq!(Error::Expired.to_string(), "invoice has expired");
        let paid = LockUsed {
            on: "@demo2".into(),
            index: 1,
            squashed: true,
        };
        assert_eq!(
            paid.to_string(),
            "invoice already paid on @demo2 at index 1; get a new invoice"
        );
        let elsewhere = LockUsed {
            on: "@demo1".into(),
            index: 4,
            squashed: false,
        };
        assert_eq!(
            elsewhere.to_string(),
            "invoice already committed on @demo1 at index 4, not yet squashed"
        );
    }
}
