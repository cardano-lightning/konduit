//! What goes ahead without asking: the policy's call, not the operation's. Nothing happens
//! implicitly: a payment past the policy is asked about ([`crate::confirm`]), a squash the
//! adaptor needs first is an error, unless the policy says otherwise. It grows here: rejecting
//! past a limit, an fx-rate bound.

use konduit_l2_dto::quote;

/// What a consumer lets go ahead unasked (`[policy]` in the CLI's config). The default asks about
/// everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Deserialize),
    serde(default, deny_unknown_fields)
)]
pub struct Policy {
    /// The most fee (lovelace) a quote may charge to be paid without asking. None: ask always.
    pub max_fee: Option<u64>,
    /// Squashes. `Auto`: a payment squashes first (the null squash, or what the adaptor
    /// proposes), and proposals are signed (only ever cheques the stubs show we signed). `Ask`:
    /// a payment that needs a squash first fails saying so, and a proposal is asked about.
    pub squash: Consent,
}

/// Whether something goes ahead unasked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Deserialize),
    serde(rename_all = "lowercase")
)]
pub enum Consent {
    #[default]
    Ask,
    Auto,
}

impl Policy {
    /// Whether `quote` is paid unasked.
    pub fn pay(&self, quote: &quote::Response) -> Consent {
        match self.max_fee {
            Some(max) if quote.fee <= max => Consent::Auto,
            _ => Consent::Ask,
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
        assert_eq!(policy.pay(&quote(3_000)), Consent::Auto);
        assert_eq!(policy.pay(&quote(3_001)), Consent::Ask);
        assert_eq!(Policy::default().pay(&quote(0)), Consent::Ask);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn squashes_are_asked_about_unless_auto() {
        assert_eq!(Policy::default().squash, Consent::Ask);
        let auto: Policy = toml::from_str("squash = \"auto\"").unwrap();
        assert_eq!(auto.squash, Consent::Auto);
        assert!(toml::from_str::<Policy>("squash = \"sometimes\"").is_err());
    }
}
