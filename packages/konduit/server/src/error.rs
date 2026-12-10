use crate::{db, time};
use konduit_core::Keytag;

/// Every way the server's background work fails: the index sync, unlocks, claims, and building
/// its rails. Request handling has its own error, with HTTP statuses (`server::data::Error`).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The chain backend, as it said.
    #[error("chain: {0}")]
    Chain(String),
    #[error(transparent)]
    Db(#[from] db::Error),
    #[error(transparent)]
    Claim(#[from] konduit_claim::Error),
    #[error(transparent)]
    Time(#[from] time::Error),
    /// A channel listed a moment ago is gone from the db.
    #[error("channel {0} vanished")]
    Vanished(Keytag),
    /// The cln rail couldn't start, as it said.
    #[error("cln: {0}")]
    Cln(String),
    /// The bln client couldn't be built, as it said.
    #[error("bln: {0}")]
    Bln(String),
}

impl Error {
    pub(crate) fn chain(e: impl std::fmt::Display) -> Self {
        Error::Chain(format!("{e:#}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages() {
        assert_eq!(Error::chain("timed out").to_string(), "chain: timed out");
        assert_eq!(Error::Cln("no key".into()).to_string(), "cln: no key");
        assert_eq!(
            Error::Bln("bad macaroon".into()).to_string(),
            "bln: bad macaroon"
        );
    }
}
