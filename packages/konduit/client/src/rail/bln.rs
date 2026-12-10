//! Consumer-side instruction handling for the BLN rail.

use crate::pay::{Ask, Payment};
use bln_dto::CommitInstruction;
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

/// Paying the BOLT11 invoice `text` (parsed: `invoice`) for `amount` lovelace. Its expiry is the
/// adaptor's to check: it says only by when a payment must start.
pub fn payment(
    text: &str,
    invoice: &bln_sdk::types::Invoice,
    amount: u64,
) -> anyhow::Result<Payment> {
    Ok(Payment {
        ask: Ask::Bln {
            invoice_msat: invoice.amount_msat,
            amount,
        },
        rail: RAIL,
        amount,
        lock: konduit_core::Lock(invoice.payment_hash),
        quote: quote_instruction(text.to_string())?,
        commit: commit_instruction(text.to_string())?,
        expires: None,
    })
}
