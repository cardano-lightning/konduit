//! Backend selection for the client's L1 arm: the config's `[cardano]` table, as the server's.
//!
//! Only blockfrost is always available: the node-backed backends are behind
//! the `node` feature, since their transports don't build for wasm.

use anyhow::Context;
use cardano_connector::CardanoConnector;
use cardano_connector_direct::Blockfrost;
use cardano_sdk::{
    Credential, Input, Network, Output, ProtocolParameters, PublicNetwork, Transaction,
    transaction::state::ReadyForSigning,
};
use serde::Deserialize;
use std::collections::BTreeMap;

#[cfg(feature = "node")]
use cardano_connector_node::{Config as NodeConfig, Node};
#[cfg(feature = "node")]
use std::path::PathBuf;

/// Which chain backend the L1 commands talk to: `backend = "blockfrost"` (or `node`,
/// `kupo-node`), beside its own fields.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "backend", rename_all = "kebab-case")]
pub enum Config {
    /// blockfrost.io; the network follows from the project id.
    Blockfrost { project_id: String },
    #[cfg(feature = "node")]
    Node {
        socket: PathBuf,
        #[serde(deserialize_with = "konduit_config::num::deserialize")]
        network_magic: u64,
    },
    #[cfg(feature = "node")]
    KupoNode {
        socket: PathBuf,
        #[serde(deserialize_with = "konduit_config::num::deserialize")]
        network_magic: u64,
        #[serde(default = "default_kupo_uri")]
        kupo_uri: String,
    },
}

#[cfg(feature = "node")]
fn default_kupo_uri() -> String {
    "http://127.0.0.1:1443".to_string()
}

impl Config {
    /// The network, as the config says, without connecting. `None` for a blockfrost project
    /// id that names no network.
    pub fn network(&self) -> Option<Network> {
        match self {
            Self::Blockfrost { project_id } => project_id
                .get(0..7)
                .and_then(|prefix| PublicNetwork::try_from(prefix).ok())
                .map(Network::from),
            #[cfg(feature = "node")]
            Self::Node { network_magic, .. } | Self::KupoNode { network_magic, .. } => {
                Some(Network::from(*network_magic))
            }
        }
    }

    /// Connects, then health-checks: a dead socket should fail here, naming it, rather than
    /// inside whatever L1 query runs first.
    pub async fn connect(&self) -> anyhow::Result<Connector> {
        let connector = match self {
            Self::Blockfrost { project_id } => {
                Connector::Blockfrost(Blockfrost::new(project_id.clone()))
            }
            #[cfg(feature = "node")]
            Self::Node {
                socket,
                network_magic,
            } => {
                let node = Node::connect(NodeConfig::new(socket.clone(), *network_magic))
                    .await
                    .with_context(|| {
                        format!(
                            "failed to connect to local Cardano node at {} (network magic {network_magic})",
                            socket.display()
                        )
                    })?;
                Connector::Node(Box::new(node))
            }
            #[cfg(feature = "node")]
            Self::KupoNode {
                socket,
                network_magic,
                kupo_uri,
            } => {
                let node = NodeConfig::new(socket.clone(), *network_magic);
                let client = cardano_connector_kupo_node::KupoNode::connect(kupo_uri, node)
                    .await
                    .with_context(|| {
                        format!("failed to connect Kupo + node backend at {kupo_uri}")
                    })?;
                Connector::KupoNode(Box::new(client))
            }
        };
        connector
            .health()
            .await
            .context("Cardano backend not answering")?;
        Ok(connector)
    }
}

/// The backend the config chose, as one type. The cli's own: it is the
/// executable that names backends, so the enum lives here, not in the library.
pub enum Connector {
    Blockfrost(Blockfrost),
    #[cfg(feature = "node")]
    Node(Box<Node>),
    #[cfg(feature = "node")]
    KupoNode(Box<cardano_connector_kupo_node::KupoNode>),
}

impl CardanoConnector for Connector {
    fn network(&self) -> Network {
        match self {
            Self::Blockfrost(c) => c.network(),
            #[cfg(feature = "node")]
            Self::Node(c) => c.network(),
            #[cfg(feature = "node")]
            Self::KupoNode(c) => c.network(),
        }
    }

    async fn health(&self) -> anyhow::Result<String> {
        match self {
            Self::Blockfrost(c) => c.health().await,
            #[cfg(feature = "node")]
            Self::Node(c) => c.health().await,
            #[cfg(feature = "node")]
            Self::KupoNode(c) => c.health().await,
        }
    }

    async fn protocol_parameters(&self) -> anyhow::Result<ProtocolParameters> {
        match self {
            Self::Blockfrost(c) => c.protocol_parameters().await,
            #[cfg(feature = "node")]
            Self::Node(c) => c.protocol_parameters().await,
            #[cfg(feature = "node")]
            Self::KupoNode(c) => c.protocol_parameters().await,
        }
    }

    async fn utxos_at(
        &self,
        payment: &Credential,
        delegation: Option<&Credential>,
    ) -> anyhow::Result<BTreeMap<Input, Output>> {
        match self {
            Self::Blockfrost(c) => c.utxos_at(payment, delegation).await,
            #[cfg(feature = "node")]
            Self::Node(c) => c.utxos_at(payment, delegation).await,
            #[cfg(feature = "node")]
            Self::KupoNode(c) => c.utxos_at(payment, delegation).await,
        }
    }

    async fn submit(&self, transaction: &Transaction<ReadyForSigning>) -> anyhow::Result<()> {
        match self {
            Self::Blockfrost(c) => c.submit(transaction).await,
            #[cfg(feature = "node")]
            Self::Node(c) => c.submit(transaction).await,
            #[cfg(feature = "node")]
            Self::KupoNode(c) => c.submit(transaction).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_network_is_known_without_connecting() {
        let blockfrost = |id: &str| Config::Blockfrost {
            project_id: id.to_string(),
        };
        assert_eq!(
            blockfrost("preprodABC123").network(),
            Some(Network::PREPROD)
        );
        assert_eq!(blockfrost("nonsense").network(), None);
        assert_eq!(blockfrost("pre").network(), None);
        #[cfg(feature = "node")]
        assert_eq!(
            Config::KupoNode {
                socket: "x".into(),
                network_magic: 42,
                kupo_uri: default_kupo_uri(),
            }
            .network(),
            Some(Network::from(42))
        );
    }
}
