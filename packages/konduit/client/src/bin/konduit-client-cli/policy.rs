//! What goes ahead without asking: the policy's call, not the command's. Nothing happens
//! implicitly: a payment past the policy is asked about, a squash the adaptor needs first is an
//! error, unless the policy (or `-y`) says otherwise. It grows here: rejecting past a limit,
//! an fx-rate bound.

use konduit_l2_dto::quote;
use serde::Deserialize;

/// `[policy]` in the config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    /// The most fee (lovelace) a quote may charge to be paid without asking. None: ask always.
    pub max_fee: Option<u64>,
    /// Squashes: whether a payment squashes first, and squash proposals are signed, unasked.
    pub squash: Squash,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Squash {
    /// A payment that needs a squash first fails saying so; a proposal is asked about.
    #[default]
    Manual,
    /// A payment squashes first (the null squash, or what the adaptor proposes); proposals are
    /// signed (only ever cheques the book shows we signed).
    Auto,
}

/// What the policy says of an offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Accept,
    Ask,
}

impl Policy {
    pub fn pay(&self, quote: &quote::Response) -> Verdict {
        match self.max_fee {
            Some(max) if quote.fee <= max => Verdict::Accept,
            _ => Verdict::Ask,
        }
    }

    pub fn squash(&self) -> Verdict {
        match self.squash {
            Squash::Auto => Verdict::Accept,
            Squash::Manual => Verdict::Ask,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quote(fee: u64) -> quote::Response {
        quote::Response {
            index: 1,
            amount: 1_000 + fee,
            relative_timeout: 60_000,
            fee,
        }
    }

    #[test]
    fn a_fee_within_the_ceiling_is_paid_else_asked() {
        let policy = Policy {
            max_fee: Some(3_000),
            ..Policy::default()
        };
        assert_eq!(policy.pay(&quote(3_000)), Verdict::Accept);
        assert_eq!(policy.pay(&quote(3_001)), Verdict::Ask);
        assert_eq!(Policy::default().pay(&quote(0)), Verdict::Ask);
    }

    #[test]
    fn squashes_are_manual_unless_auto() {
        assert_eq!(Policy::default().squash(), Verdict::Ask);
        let auto: Policy = toml::from_str("squash = \"auto\"").unwrap();
        assert_eq!(auto.squash(), Verdict::Accept);
        assert!(toml::from_str::<Policy>("squash = \"sometimes\"").is_err());
    }
}
