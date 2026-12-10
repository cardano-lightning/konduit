use crate::{DataError, IndexesError, ParseError, SquashBodyError, VerifyError, receipt};

/// Every way konduit-core can fail. Each operation returns the error of its own module; this
/// wraps them for a caller that handles them together.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error(transparent)]
    Parse(#[from] ParseError),
    #[error(transparent)]
    Data(#[from] DataError),
    #[error(transparent)]
    Verify(#[from] VerifyError),
    #[error(transparent)]
    Indexes(#[from] IndexesError),
    #[error(transparent)]
    SquashBody(#[from] SquashBodyError),
    #[error(transparent)]
    Receipt(#[from] receipt::Error),
}
