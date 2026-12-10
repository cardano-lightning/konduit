use crate::IndexesError;

/// Error type for parsing and conversion failures on primitive types.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ParseError {
    #[error("invalid hex: {0}")]
    Hex(hex::FromHexError),

    #[error("invalid integer: {0}")]
    Int(std::num::ParseIntError),

    #[error("expected {expected} bytes, got {got}")]
    WrongLength { expected: usize, got: usize },

    #[error("unknown time unit {0:?}: expected ms, s, min or h")]
    TimeUnit(String),

    #[error("invalid indexes: {0}")]
    Indexes(IndexesError),
}

impl From<hex::FromHexError> for ParseError {
    fn from(e: hex::FromHexError) -> Self {
        ParseError::Hex(e)
    }
}

impl From<std::num::ParseIntError> for ParseError {
    fn from(e: std::num::ParseIntError) -> Self {
        ParseError::Int(e)
    }
}
