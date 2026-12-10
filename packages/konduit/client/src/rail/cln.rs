//! The consumer side of the cln rail: the little that is cln's own.
//!
//! A rail carries a payment onward, and originating one is not a rail's
//! job — so this is not a client of its own. It is the instruction a cln
//! rail is written with, the rail's name, and the invoice request that is
//! made to the payee rather than to the konduit. Everything else is
//! `l2`'s, which knows no rail.
//!
//! The instruction encodes as JSON because [`crate::Adaptor`] speaks
//! JSON; a konduit reads the instruction back in whichever codec the
//! request arrived in.

use crate::{
    Error, adaptor,
    pay::{Ask, Payment},
};
use cln_dto::{commit, quote};
use http_client::{Transport, codec};
use konduit_core::VerifyingKey;
use konduit_rail::Rail;

pub use cln_dto::invoice;

/// The name the rail registers under, taken from the rail itself so the
/// two cannot drift.
pub const RAIL: &str = <cln_rail::Ctx as Rail>::NAME;

/// Encodes the CLN-specific quote instruction for `/pay/cln/quote`.
pub fn quote_instruction(payee: VerifyingKey) -> Vec<u8> {
    serde_json::to_vec(&quote::Request { payee }).expect("a key always encodes as json")
}

/// Encodes the CLN-specific commit instruction for `/pay/cln/commit`.
pub fn commit_instruction(payee: VerifyingKey, amount: u64) -> Vec<u8> {
    serde_json::to_vec(&commit::Request { payee, amount })
        .expect("a key and an amount always encode as json")
}

/// Asks a payee for an invoice. Unauthenticated and over no channel: the
/// payee is not the konduit this client has one with, so it takes a
/// client of its own.
pub async fn request_invoice<T: Transport>(
    payee: &http_client::Client<T, codec::Json>,
    amount: u64,
) -> Result<invoice::Response, Error> {
    payee
        .post::<invoice::Request, invoice::Response>(
            "/pay/konduit/invoice",
            &invoice::Request { amount },
        )
        .await
        .map_err(|e| Error::Payee {
            url: payee.base_url().to_string(),
            error: adaptor::Error::from_client(e),
        })
}

/// Paying the payee at `payee` its `invoice`.
pub fn payment(payee: &str, invoice: &invoice::Response) -> Payment {
    Payment {
        ask: Ask::Cln {
            payee: payee.to_string(),
            payee_key: invoice.payee.to_string(),
            amount: invoice.amount,
        },
        rail: RAIL,
        amount: invoice.amount,
        lock: invoice.lock,
        quote: quote_instruction(invoice.payee),
        commit: commit_instruction(invoice.payee, invoice.amount),
        expires: Some(invoice.timeout),
    }
}
