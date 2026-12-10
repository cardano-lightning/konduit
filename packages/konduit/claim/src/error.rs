use cardano_sdk::Hash;
use konduit_tx2::{KONDUIT_VALIDATOR, queue::BuildError};

/// Every way a claim tick fails.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The chain backend, as it said.
    #[error("chain: {0}")]
    Chain(String),
    /// No utxo at the host address holds the konduit validator. `candidates`: the scripts
    /// that are there, each as `<input> hash=<hash> version=<version>`.
    #[error(
        "no reference script at host address {host}: {found} utxo(s), scripts: {}; expected hash {}",
        if candidates.is_empty() { "none".to_string() } else { candidates.join(", ") },
        KONDUIT_VALIDATOR.hash
    )]
    NoReference {
        host: String,
        found: usize,
        candidates: Vec<String>,
    },
    /// The node refused the claim tx.
    #[error("submitting claim tx {txid}: {why}")]
    Submit { txid: Hash<32>, why: String },
    #[error(transparent)]
    Build(#[from] BuildError),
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
        let e = Error::NoReference {
            host: "addr_test1x".into(),
            found: 2,
            candidates: vec![],
        };
        assert_eq!(
            e.to_string(),
            format!(
                "no reference script at host address addr_test1x: 2 utxo(s), scripts: none; expected hash {}",
                KONDUIT_VALIDATOR.hash
            )
        );
        let e = Error::Submit {
            txid: Hash::<32>::from([0; 32]),
            why: "fee too small".into(),
        };
        assert!(e.to_string().ends_with(": fee too small"), "{e}");
    }
}
