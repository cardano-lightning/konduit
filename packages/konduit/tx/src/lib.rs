//! Abandoned: only `konduit-cli` uses this; new code uses `konduit-tx2`. See README.
/// Konduit validator
mod validator;
pub use validator::*;

/// Generic containers
mod utxo;
mod utxo_and;
mod utxos;

pub use utxo::Utxo;
pub use utxo_and::UtxoAnd;
pub use utxos::Utxos;

/// Time
mod bounds;
pub use bounds::Bounds;

/// Various pieces of konduit channels
mod open;
pub use open::Open;

mod channel;
mod channel_utxo;
mod variables;

mod step_error;
pub use step_error::StepError;
mod step_to;

mod stepped;
mod stepped_utxo;
mod stepped_utxos;

pub use channel::Channel;
pub use channel_utxo::ChannelUtxo;
pub use step_to::StepTo;
pub use stepped::Stepped;
pub use stepped_utxo::SteppedUtxo;
pub use stepped_utxos::SteppedUtxos;
pub use variables::Variables;

/// Network params
mod network_parameters;
pub use network_parameters::NetworkParameters;

/// Fuel / wallet utxos
pub mod fuel;

/// Tx
pub mod tx;

pub mod adaptor;
pub use adaptor::InsufficientTotalGain;
pub mod admin;

mod error;
pub use error::Error;
pub mod consumer;

mod key_conversion;
pub use key_conversion::{
    from_signature, from_signing_key, from_verifying_key, to_signature, to_signing_key,
    to_verifying_key,
};
