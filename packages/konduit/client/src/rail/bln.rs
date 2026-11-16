//! Consumer-side instruction handling for the BLN rail.
//!
//! The consumer pay flow is quote, commit, then squash to resolve. This
//! module supplies BLN-specific instructions; the stage methods use the
//! shared L2 client. The signed invoice is the instruction at both quote
//! and commit stages.

use bln_dto::CommitInstruction;
use konduit_l2_dto::{commit as l2_commit, quote as payment_quote};
use konduit_rail::Rail;

pub const RAIL: &str = bln_rail::Bln::NAME;

pub use bln_dto::QuoteInstruction;

/// Encodes the BLN-specific quote instruction for `/pay/bln/quote`.
pub fn quote_instruction(invoice: String) -> anyhow::Result<Vec<u8>> {
    serde_json::to_vec(&QuoteInstruction { invoice }).map_err(anyhow::Error::from)
}

/// Encodes the BLN-specific commit instruction for `/pay/bln/commit`.
pub fn commit_instruction(invoice: String) -> anyhow::Result<Vec<u8>> {
    serde_json::to_vec(&CommitInstruction { invoice }).map_err(anyhow::Error::from)
}

/// Commits this stage of the pay flow through `/pay/{RAIL}/commit`.
pub async fn commit<T: http_client::Transport>(
    l2: &crate::l2::Client<'_, T>,
    lock: konduit_core::Lock,
    quote: &payment_quote::Response,
    instruction: Vec<u8>,
) -> anyhow::Result<l2_commit::Response>
where
    T::Error: Into<anyhow::Error>,
{
    l2.commit(RAIL, lock, quote, instruction).await
}
