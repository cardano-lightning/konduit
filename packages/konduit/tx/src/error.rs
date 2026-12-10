use crate::{InsufficientTotalGain, UnknownPlutusVersion};

/// Every way konduit-tx can fail.
#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("no konduit reference script among the utxos")]
    NoReference,
    #[error("reference script required when stepping channels")]
    ReferenceRequired,
    #[error("insufficient funds: {amount} lovelace not covered")]
    InsufficientFunds { amount: u64 },
    #[error("nothing to do: no opens and no steps")]
    Empty,
    #[error(transparent)]
    Gain(#[from] InsufficientTotalGain),
    #[error(transparent)]
    PlutusVersion(#[from] UnknownPlutusVersion),
    /// The tx builder failed, with its whole chain of causes (script traces included).
    #[error("sdk: {0}")]
    Sdk(String),
}

impl Error {
    pub(crate) fn sdk(e: impl std::fmt::Display) -> Self {
        Error::Sdk(format!("{e:#}"))
    }
}
