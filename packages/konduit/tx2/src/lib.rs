//! Konduit tx building. Sans-io: no clock, no chain, no network. Callers pass in the time (as
//! an [`Interval`]), the chain view and the wallet's utxos, and send what comes back.

pub mod fuel;

//TODO:: Upstream this!
pub mod currency;
pub use currency::Currency;

pub mod network_parameters;
pub use network_parameters::NetworkParameters;

pub mod channel;
pub use channel::Channel;

pub mod queue;
pub use queue::{Queue, Ref, Saved};

pub mod plain;

pub mod step;

pub mod interval;
pub use interval::Interval;

pub mod validator;
pub use validator::*;

mod error;
pub use error::Error;

mod cbor_box;

/// Test fixtures: keys, channels as utxos, a wallet; for this crate's tests and its users'.
#[cfg(any(test, feature = "fixtures"))]
pub mod fixtures;
