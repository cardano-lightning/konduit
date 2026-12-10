use wasm_bindgen::prelude::*;

/// What JS sees of a failure: its message. Typed underneath ([`Reason`]).
#[wasm_bindgen]
#[derive(Debug)]
/// @hidden
pub struct Error(Reason);

#[wasm_bindgen]
impl Error {
    #[wasm_bindgen(getter, js_name = "message")]
    pub fn _wasm_message(&self) -> String {
        self.0.to_string()
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl Error {
    pub fn reason(&self) -> &Reason {
        &self.0
    }
}

/// Every way a call into the wasm API fails.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Reason {
    #[error(transparent)]
    Client(#[from] konduit_client::Error),
    /// An exchange with the adaptor (which one, the caller knows).
    #[error(transparent)]
    L2(#[from] konduit_client::l2::Error),
    #[error(transparent)]
    Adaptor(#[from] konduit_client::adaptor::Error),
    #[error(transparent)]
    Core(#[from] konduit_core::Error),
    /// The chain backend, as it said.
    #[error("chain: {0}")]
    Chain(String),
    #[error("no connector set")]
    NoConnector,
    #[error("no adaptor set")]
    NoAdaptor,
    /// The adaptor speaks for no channel yet.
    #[error("no channel: no tag set on the adaptor")]
    NoTag,
    /// The adaptor shows unlocked cheques the squash just now should have taken in.
    #[error("unlocked cheques left after squashing")]
    UnlockedAfterSquash,
    /// An argument that doesn't parse.
    #[error("invalid {what}: {why}")]
    Invalid { what: &'static str, why: String },
    #[error("logging: {0}")]
    Logging(String),
}

impl<E: Into<Reason>> From<E> for Error {
    fn from(e: E) -> Self {
        Self(e.into())
    }
}

impl Reason {
    pub(crate) fn chain(e: impl std::fmt::Display) -> Self {
        Reason::Chain(format!("{e:#}"))
    }

    pub(crate) fn invalid(what: &'static str, why: impl std::fmt::Display) -> Self {
        Reason::Invalid {
            what,
            why: why.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages() {
        assert_eq!(
            Error::from(Reason::invalid("lock", "odd length")).to_string(),
            "invalid lock: odd length"
        );
        assert_eq!(
            Reason::NoTag.to_string(),
            "no channel: no tag set on the adaptor"
        );
    }
}
