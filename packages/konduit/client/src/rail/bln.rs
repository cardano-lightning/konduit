//! Consumer-side instruction handling for the BLN rail.

use bln_dto::CommitInstruction;
use konduit_l2_dto::{commit as l2_commit, quote as payment_quote};
use konduit_rail::Rail;

pub use bln_dto::QuoteInstruction;

pub const RAIL: &str = bln_rail::Bln::NAME;

/// Encodes the invoice that the BLN rail will quote against.
pub fn quote_instruction(invoice: String) -> anyhow::Result<Vec<u8>> {
    serde_json::to_vec(&QuoteInstruction { invoice }).map_err(anyhow::Error::from)
}

/// Encodes the invoice that the BLN rail will pay.
pub fn commit_instruction(invoice: String) -> anyhow::Result<Vec<u8>> {
    serde_json::to_vec(&CommitInstruction { invoice }).map_err(anyhow::Error::from)
}

/// Commits this stage of the pay flow through `/pay/{RAIL}/commit`.
pub async fn commit<T: http_client::Transport, S: crate::signer::Signer>(
    l2: &crate::l2::Client<'_, T, S>,
    stubs: &mut crate::stubs::Stubs,
    save: &mut impl FnMut(&crate::stubs::StubChange) -> anyhow::Result<()>,
    lock: konduit_core::Lock,
    quote: &payment_quote::Response,
    instruction: Vec<u8>,
) -> anyhow::Result<l2_commit::Response>
where
    T::Error: Into<anyhow::Error>,
{
    l2.commit(stubs, save, RAIL, lock, quote, instruction).await
}
