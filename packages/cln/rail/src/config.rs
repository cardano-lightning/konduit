use serde::{Deserialize, Serialize};

use crate::{channels, commits, signer};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Config {
    pub signer: signer::Config,
    /// Who this rail can reach. The channels with them are found on chain.
    pub outbound: channels::Config,
    /// Where the rail keeps what it has committed, so a restart between
    /// a commit and its reveal does not lose the secret.
    pub known_commits: commits::Config,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    #[error(
        "`outbound.channels` is gone: the rail finds its channels on chain; remove it from the config"
    )]
    ChannelsGone,
}

impl Config {
    /// Refuses a config that still names its channels: they would be ignored, and the operator
    /// would think them in use.
    pub fn verify(&self) -> Result<(), Error> {
        match self.outbound.channels {
            Some(_) => Err(Error::ChannelsGone),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_keys_alone_verify() {
        assert!(Config::default().verify().is_ok());
    }

    #[test]
    fn a_config_that_names_channels_is_refused() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "signer": { "key": "00".repeat(32) },
            "outbound": {
                "known_keys": [],
                "channels": [{ "key": "11".repeat(32), "tag": "aa" }],
            },
            "known_commits": {},
        }))
        .unwrap();
        assert!(matches!(config.verify(), Err(Error::ChannelsGone)));
    }
}
