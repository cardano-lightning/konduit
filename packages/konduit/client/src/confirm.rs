//! Asking the user: the one hook the core calls on a UI. An operation that needs a yes the
//! [`crate::policy::Policy`] doesn't give shows an [`Offer`] and waits; a no is
//! [`Error::Declined`]. A CLI reads a line, a GUI opens a dialog; a caller that wants no
//! questions answers from its own rule.

use crate::{pay::Ask, view::Preview};
use konduit_core::SquashProposal;
use konduit_l2_dto::quote;

/// What the user is asked to agree to. Serialised (untagged), each is its own fields.
#[derive(Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize), serde(untagged))]
pub enum Offer<'a> {
    /// A tx to sign and submit.
    Submit(&'a Preview),
    /// The adaptor's quote, to pay.
    Pay {
        adaptor: &'a str,
        ask: &'a Ask,
        quote: &'a quote::Response,
    },
    /// The adaptor's squash proposal, to sign, against what it holds now.
    Squash {
        adaptor: &'a str,
        squash_amount: u64,
        squash_index: u64,
        /// What the adaptor holds from us now.
        current_amount: u64,
        current_index: u64,
        /// Cheques it unlocked, which the squash takes in.
        unlocked: usize,
    },
}

impl<'a> Offer<'a> {
    pub fn squash(adaptor: &'a str, proposal: &SquashProposal) -> Self {
        let (next, now) = (&proposal.proposal, proposal.current.body());
        Self::Squash {
            adaptor,
            squash_amount: next.amount(),
            squash_index: next.index(),
            current_amount: now.amount(),
            current_index: now.index(),
            unlocked: proposal.unlockeds.len(),
        }
    }

    /// What a no leaves undone.
    fn undone(&self) -> &'static str {
        match self {
            Self::Submit(_) => "submitted",
            Self::Pay { .. } => "paid",
            Self::Squash { .. } => "signed",
        }
    }
}

/// The UI's answer to an [`Offer`]: yes or no. [`Error::Unasked`] is a failure to ask, not a no.
pub trait Confirm {
    fn confirm(&self, offer: &Offer<'_>) -> impl Future<Output = Result<bool, Error>>;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// A no: a caller that asked for something must not take nothing for success.
    #[error("declined: nothing was {0}")]
    Declined(&'static str),
    /// The question couldn't be put, or its answer read.
    #[error("couldn't ask: {0}")]
    Unasked(String),
}

/// Goes ahead if `accepted` (the policy said yes), else asks; a no is [`Error::Declined`].
pub async fn agree(confirm: &impl Confirm, accepted: bool, offer: Offer<'_>) -> Result<(), Error> {
    if accepted || confirm.confirm(&offer).await? {
        Ok(())
    } else {
        Err(Error::Declined(offer.undone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declined_says_what_was_not_done() {
        assert_eq!(
            Error::Unasked("stdin closed".into()).to_string(),
            "couldn't ask: stdin closed"
        );
        assert_eq!(
            Error::Declined("paid").to_string(),
            "declined: nothing was paid"
        );
    }
}
