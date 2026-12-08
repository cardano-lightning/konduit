//! The rail commit operation: a request, successful response, or handled error.

use crate::quote;
use konduit_core::Secret;

/// Inputs needed to attempt the outbound leg within verified constraints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request<I> {
    pub constraints: crate::Constraints,
    pub instruction: I,
}

/// Successful commit response: the outbound leg paid, or remains pending.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    Success(Secret),
    Pending,
}

/// A handled failure, preserving whether an outbound payment may exist.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Before(#[from] BeforeError),
    #[error(transparent)]
    After(#[from] AfterError),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BeforeError {
    #[error(transparent)]
    Quote(#[from] quote::Error),
    #[error("insufficient margin: {0}")]
    InsufficientMargin(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, serde::Serialize, serde::Deserialize)]
pub enum AfterError {
    #[error("outbound rejected: {0}")]
    OutboundRejected(String),
    #[error("outbound timeout: {0}")]
    OutboundTimeout(String),
}

impl BeforeError {
    /// The message alone, without the slug.
    pub fn detail(&self) -> String {
        match self {
            Self::Quote(error) => error.detail(),
            Self::InsufficientMargin(s) => s.clone(),
        }
    }

    pub fn slug(&self) -> &'static str {
        match self {
            Self::Quote(error) => error.slug(),
            Self::InsufficientMargin(_) => "insufficient-margin",
        }
    }

    pub fn status(&self) -> u16 {
        match self {
            Self::Quote(error) => error.status(),
            Self::InsufficientMargin(_) => 422,
        }
    }
}

impl AfterError {
    /// The message alone, without the slug.
    pub fn detail(&self) -> String {
        match self {
            Self::OutboundRejected(s) | Self::OutboundTimeout(s) => s.clone(),
        }
    }

    pub fn slug(&self) -> &'static str {
        match self {
            Self::OutboundRejected(_) => "outbound-rejected",
            Self::OutboundTimeout(_) => "outbound-timeout",
        }
    }

    pub fn status(&self) -> u16 {
        match self {
            Self::OutboundRejected(_) => 502,
            Self::OutboundTimeout(_) => 504,
        }
    }
}

impl Error {
    /// The message alone, without the slug.
    pub fn detail(&self) -> String {
        match self {
            Self::Before(error) => error.detail(),
            Self::After(error) => error.detail(),
        }
    }

    pub fn slug(&self) -> &'static str {
        match self {
            Self::Before(error) => error.slug(),
            Self::After(error) => error.slug(),
        }
    }

    pub fn status(&self) -> u16 {
        match self {
            Self::Before(error) => error.status(),
            Self::After(error) => error.status(),
        }
    }
}

/// Delayed resolution of a previous commit. A post-commit error can still
/// be learned here after the initial request returned pending.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Success(Secret),
    Pending,
    Unknown,
    Failed(AfterError),
}

#[cfg(test)]
mod tests {
    use super::{AfterError, BeforeError, Error};
    use crate::quote;

    #[test]
    fn commit_error_identifiers_and_statuses_preserve_commit_state() {
        let before = Error::Before(BeforeError::InsufficientMargin(String::new()));
        assert_eq!(
            (before.slug(), before.status()),
            ("insufficient-margin", 422)
        );

        let quote_error =
            Error::Before(BeforeError::Quote(quote::Error::Unroutable(String::new())));
        assert_eq!(
            (quote_error.slug(), quote_error.status()),
            ("unroutable", 422)
        );

        let rejected = Error::After(AfterError::OutboundRejected(String::new()));
        assert_eq!(
            (rejected.slug(), rejected.status()),
            ("outbound-rejected", 502)
        );
        let timeout = Error::After(AfterError::OutboundTimeout(String::new()));
        assert_eq!(
            (timeout.slug(), timeout.status()),
            ("outbound-timeout", 504)
        );
    }
}
