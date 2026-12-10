//! The adaptor's claims: what to take from its channels on chain, and when.
//!
//! - [`decide`]: which claims are worth a tx. Pure.
//! - [`state`]: a queue kept across ticks, tracking sent txs until they land or die. Sans-io.
//! - [`claimer`]: the io around it: chain, wallet, clock, sign, submit.
//!
//! A library the server runs for now; its own process later.

pub mod decide;
pub use decide::{Claimable, Decision, InsufficientTotalGain};

pub mod state;
pub use state::{State, Tick};

pub mod claimer;
pub use claimer::{Claimer, Report};

mod error;
pub use error::Error;
