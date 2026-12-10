//! Every way the client fails. Each area has its own enum ([`adaptor::Error`], [`l1::Error`],
//! [`l2::Error`], ...); [`Error`] wraps them, and every operation of [`crate::Ctx`] returns it.
//! Its `Display` is one line, the whole story: what failed, then the fact.

use crate::{
    adaptor, config::NoAdaptor, confirm, keyring::KeyringError, l1, l2, pay, resolve, stubs,
};
use konduit_tx2::queue::BuildError;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Asking the named adaptor, about the channel tagged `on` (if any).
    #[error("adaptor {name}{}: {error}", on.as_deref().map(|t| format!(" on {t}")).unwrap_or_default())]
    Adaptor {
        name: String,
        /// The channel's tag, as a person names it (`@demo`).
        on: Option<String>,
        error: adaptor::Error,
    },
    /// Asking a payee for an invoice.
    #[error("payee {url}: {error}")]
    Payee { url: String, error: adaptor::Error },
    /// The chain backend, as it said.
    #[error("chain: {0}")]
    Chain(String),
    /// The wallet, as it said.
    #[error("wallet: {0}")]
    Wallet(String),
    /// A signer other than the keyring's.
    #[error("signing failed: {0}")]
    Sign(String),
    #[error(transparent)]
    Select(#[from] resolve::Error),
    #[error(transparent)]
    NoAdaptor(#[from] NoAdaptor),
    #[error(transparent)]
    Stage(#[from] l1::StageError),
    #[error(transparent)]
    L1(#[from] l1::Error),
    /// An exchange with an adaptor that failed other than by the adaptor's answer.
    #[error(transparent)]
    L2(l2::Error),
    #[error(transparent)]
    Pay(#[from] pay::Error),
    #[error(transparent)]
    Confirm(#[from] confirm::Error),
    #[error(transparent)]
    Keyring(#[from] KeyringError),
    #[error(transparent)]
    Stubs(#[from] stubs::Error),
}

impl Error {
    /// What the adaptor answered, if this is from asking one: without who was asked.
    pub fn adaptor(&self) -> Option<&adaptor::Error> {
        match self {
            Error::Adaptor { error, .. } => Some(error),
            _ => None,
        }
    }

    /// `e`, from an exchange with adaptor `name` about the channel tagged `on`.
    pub fn l2(e: l2::Error, name: &str, on: Option<&str>) -> Self {
        match e {
            l2::Error::Adaptor(error) => Self::adaptor_said(error, name, on),
            l2::Error::Stubs(e) => Error::Stubs(e),
            e => Error::L2(e),
        }
    }

    /// `error`, from asking adaptor `name` about the channel tagged `on`.
    pub fn adaptor_said(error: adaptor::Error, name: &str, on: Option<&str>) -> Self {
        Error::Adaptor {
            name: name.to_string(),
            on: on.map(str::to_string),
            error,
        }
    }

    /// A chain backend's error, with its causes.
    pub(crate) fn chain(e: impl std::fmt::Display) -> Self {
        Error::Chain(format!("{e:#}"))
    }

    pub(crate) fn wallet(e: impl std::fmt::Display) -> Self {
        Error::Wallet(e.to_string())
    }
}

impl From<BuildError> for Error {
    fn from(e: BuildError) -> Self {
        Error::L1(l1::Error::Build(e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_adaptors_failure_names_it_and_the_channel() {
        let e = Error::adaptor_said(adaptor::Error::NoReceipt, "gateway", Some("@demo"));
        assert_eq!(
            e.to_string(),
            "adaptor gateway on @demo: squash required: it holds none from us yet"
        );
        let e = Error::l2(
            l2::Error::Adaptor(adaptor::Error::Unreachable("connection refused".into())),
            "merchant",
            None,
        );
        assert_eq!(
            e.to_string(),
            "adaptor merchant: unreachable (connection refused)"
        );
        // Not the adaptor's: as it is.
        let e = Error::l2(l2::Error::Unverified, "g", None);
        assert_eq!(
            e.to_string(),
            "the squash the adaptor holds does not verify"
        );
    }

    #[test]
    fn foreign_errors_name_their_component() {
        assert_eq!(
            Error::chain("connection reset").to_string(),
            "chain: connection reset"
        );
        assert_eq!(Error::wallet("no utxos").to_string(), "wallet: no utxos");
        let e = Error::Payee {
            url: "http://payee".into(),
            error: adaptor::Error::Unreachable("connection refused".into()),
        };
        assert_eq!(
            e.to_string(),
            "payee http://payee: unreachable (connection refused)"
        );
    }
}
