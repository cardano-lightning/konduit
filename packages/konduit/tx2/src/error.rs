use crate::{
    channel::FromOutputError,
    fuel::SelectError,
    queue::{self, BuildError},
    step,
    validator::UnknownPlutusVersion,
};

/// Every way konduit-tx2 can fail. Each operation returns its own module's error; this wraps
/// them for a caller that handles them together.
#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error(transparent)]
    Queue(#[from] queue::Error),
    #[error(transparent)]
    Build(#[from] BuildError),
    #[error(transparent)]
    Step(#[from] step::Error),
    #[error(transparent)]
    Select(#[from] SelectError),
    #[error(transparent)]
    FromOutput(#[from] FromOutputError),
    #[error(transparent)]
    PlutusVersion(#[from] UnknownPlutusVersion),
}
