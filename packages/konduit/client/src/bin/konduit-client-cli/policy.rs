//! Whether a payment goes ahead without asking: the policy's call, not the command's. It
//! starts small (a fee ceiling, past it ask) and grows here: rejecting past a limit, an fx-rate
//! bound, squash proposals.

use konduit_l2_dto::quote;
use serde::Deserialize;

/// `[policy]` in the config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    /// The most fee (lovelace) a quote may charge to be paid without asking. None: ask always.
    pub max_fee: Option<u64>,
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
        };
        assert_eq!(policy.pay(&quote(3_000)), Verdict::Accept);
        assert_eq!(policy.pay(&quote(3_001)), Verdict::Ask);
        assert_eq!(Policy::default().pay(&quote(0)), Verdict::Ask);
    }
}
