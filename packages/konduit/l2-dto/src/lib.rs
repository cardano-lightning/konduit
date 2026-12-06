//! Shared consumer/provider L2 endpoint contracts.

mod adaptor_channel_parameters;
pub use adaptor_channel_parameters::AdaptorChannelParameters;

mod adaptor_info;

pub mod info {
    pub use crate::adaptor_info::{TosInfo, TxHelp};
    pub type Response<T = TxHelp> = crate::adaptor_info::AdaptorInfo<T>;
    pub type Error = crate::Error;
}

/// Quote stage of the L2 pay flow.
pub mod quote;

/// Commit stage of the L2 pay flow. A successful or pending commit is
/// resolved separately through [`squash`].
pub mod commit;

mod squash_status;

pub mod receipt {
    pub type Response = Option<konduit_core::WireReceipt>;
    pub type Error = konduit_core::receipt::Error;
}

pub mod squash {
    pub use crate::squash_status::SquashStatus as Response;
    pub use konduit_core::SquashProposal as Proposal;
    pub type Request = konduit_core::Squash;
    pub type Error = crate::Error;
}

/// Konduit's domain-specific API error body; this is not an RFC 9457 Problem
/// Details document. `slug` is the stable machine-readable identifier, while
/// `detail` is diagnostic text and may vary between occurrences.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "cbor", derive(minicbor::Encode, minicbor::Decode))]
pub struct Error {
    #[cfg_attr(feature = "cbor", n(0))]
    pub slug: String,
    #[cfg_attr(feature = "cbor", n(1))]
    pub status: u16,
    #[cfg_attr(feature = "cbor", n(2))]
    pub detail: String,
}

#[cfg(all(test, feature = "serde"))]
mod tests {
    use super::Error;

    #[test]
    fn domain_error_json_uses_slug_not_problem_details_type() {
        let value = serde_json::to_value(Error {
            slug: "unroutable".into(),
            status: 422,
            detail: "no route".into(),
        })
        .unwrap();

        assert_eq!(value["slug"], "unroutable");
        assert_eq!(value["status"], 422);
        assert_eq!(value["detail"], "no route");
        assert!(value.get("type").is_none());
    }
}
