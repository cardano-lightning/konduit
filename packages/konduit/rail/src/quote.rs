//! The rail quote operation: a request, successful response, or handled error.

/// Inputs needed to ask this rail for a quote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request<I> {
    pub amount: u64,
    pub instruction: I,
}

/// Successful quote response: downstream network terms, before Konduit's
/// own fee and margin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Response {
    pub fee: u64,
    pub timeout: crate::Relative,
}

/// A handled failure to establish downstream terms.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The instruction failed to deserialize. Raised by the erasing layer.
    #[error("bad instruction: {0}")]
    BadInstruction(String),
    #[error("unroutable: {0}")]
    Unroutable(String),
    #[error("amount out of range: {0}")]
    AmountOutOfRange(String),
    #[error("rail unavailable: {0}")]
    RailUnavailable(String),
    /// Placeholder: no rail fetches a rate yet.
    #[error("fx unavailable: {0}")]
    FxUnavailable(String),
}

impl Error {
    pub fn slug(&self) -> &'static str {
        match self {
            Self::BadInstruction(_) => "bad-instruction",
            Self::Unroutable(_) => "unroutable",
            Self::AmountOutOfRange(_) => "amount-out-of-range",
            Self::RailUnavailable(_) => "rail-unavailable",
            Self::FxUnavailable(_) => "fx-unavailable",
        }
    }

    /// What a person reads after the slug: the message alone, or the variant's words if it
    /// carries none (`rail unavailable`).
    pub fn detail(&self) -> String {
        let inner = match self {
            Self::BadInstruction(s)
            | Self::Unroutable(s)
            | Self::AmountOutOfRange(s)
            | Self::RailUnavailable(s)
            | Self::FxUnavailable(s) => s,
        };
        if inner.is_empty() {
            self.to_string().trim_end_matches(": ").to_string()
        } else {
            inner.clone()
        }
    }

    pub fn status(&self) -> u16 {
        match self {
            Self::BadInstruction(_) => 400,
            Self::Unroutable(_) | Self::AmountOutOfRange(_) => 422,
            Self::RailUnavailable(_) | Self::FxUnavailable(_) => 503,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Error;

    #[test]
    fn quote_error_identifiers_and_statuses_are_stable() {
        for (error, slug, status) in [
            (Error::BadInstruction(String::new()), "bad-instruction", 400),
            (Error::Unroutable(String::new()), "unroutable", 422),
            (
                Error::AmountOutOfRange(String::new()),
                "amount-out-of-range",
                422,
            ),
            (
                Error::RailUnavailable(String::new()),
                "rail-unavailable",
                503,
            ),
            (Error::FxUnavailable(String::new()), "fx-unavailable", 503),
        ] {
            assert_eq!((error.slug(), error.status()), (slug, status));
        }
    }
}
