//! One chain backend, chosen by config: the `[cardano]` table's `backend = "blockfrost"`
//! (or `utxorpc`, `node`, `kupo-node`, `floe-devnet`), beside its own fields.
//!
//! Blockfrost is always there. The others are behind features: `utxorpc`,
//! `node` (node and kupo-node), and `floe-devnet` (local Amaru only).

use anyhow::Context;
use cardano_connector::CardanoConnector;
use cardano_connector_direct::Blockfrost;
use cardano_sdk::{
    Credential, Input, Network, Output, ProtocolParameters, PublicNetwork, Transaction,
    transaction::state::ReadyForSigning,
};
use serde::Deserialize;
use std::collections::BTreeMap;

#[cfg(feature = "floe-devnet")]
mod floe_devnet;

#[cfg(feature = "node")]
use cardano_connector_kupo_node::KupoNode;
#[cfg(feature = "node")]
use cardano_connector_node::{Config as NodeConfig, Node};
#[cfg(feature = "utxorpc")]
use cardano_connector_utxorpc::UtxoRpc;
#[cfg(feature = "node")]
use std::path::PathBuf;

/// Which chain backend, and what it needs.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "backend", rename_all = "kebab-case")]
pub enum Config {
    /// blockfrost.io; the network follows from the project id.
    Blockfrost { project_id: String },
    #[cfg(feature = "utxorpc")]
    Utxorpc { uri: String, network: PublicNetwork },
    #[cfg(feature = "floe-devnet")]
    FloeDevnet {
        uri: String,
        profile: std::path::PathBuf,
    },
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
    pub fn name(&self) -> &'static str {
        match self {
            Self::Blockfrost { .. } => "blockfrost",
            #[cfg(feature = "utxorpc")]
            Self::Utxorpc { .. } => "utxorpc",
            #[cfg(feature = "floe-devnet")]
            Self::FloeDevnet { .. } => "floe-devnet",
            #[cfg(feature = "node")]
            Self::Node { .. } => "node",
            #[cfg(feature = "node")]
            Self::KupoNode { .. } => "kupo-node",
        }
    }

    /// The network, as the config says, without connecting. `None` for a blockfrost project
    /// id that names no network.
    pub fn network(&self) -> Option<Network> {
        match self {
            Self::Blockfrost { project_id } => project_id
                .get(0..7)
                .and_then(|prefix| PublicNetwork::try_from(prefix).ok())
                .map(Network::from),
            #[cfg(feature = "utxorpc")]
            Self::Utxorpc { network, .. } => Some(Network::from(*network)),
            #[cfg(feature = "floe-devnet")]
            Self::FloeDevnet { .. } => Some(floe_devnet::NETWORK),
            #[cfg(feature = "node")]
            Self::Node { network_magic, .. } | Self::KupoNode { network_magic, .. } => {
                Some(Network::from(*network_magic))
            }
        }
    }

    /// Connects, then health-checks: a dead backend should fail here, naming it, rather than
    /// inside whatever query runs first.
    pub async fn connect(&self) -> anyhow::Result<Connector> {
        let name = self.name();
        let connector = match self {
            Self::Blockfrost { project_id } => {
                Connector::Blockfrost(Blockfrost::new(project_id.clone()))
            }
            #[cfg(feature = "utxorpc")]
            Self::Utxorpc { uri, network } => {
                use cardano_connector_utxorpc::{Config, ensure_network_matches, live_network};
                let client = UtxoRpc::connect(Config::new(uri.clone(), *network))
                    .await
                    .with_context(|| format!("connecting to {name} at {uri}"))?;
                let live = live_network(uri).await?;
                ensure_network_matches(*network, live, uri)?;
                Connector::UtxoRpc(Box::new(client))
            }
            #[cfg(feature = "floe-devnet")]
            Self::FloeDevnet { uri, profile } => {
                Connector::FloeDevnet(Box::new(floe_devnet::FloeDevnet::new(uri, profile)?))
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
                let client = KupoNode::connect(kupo_uri, node).await.with_context(|| {
                    format!("failed to connect Kupo + node backend at {kupo_uri}")
                })?;
                Connector::KupoNode(Box::new(client))
            }
        };
        connector
            .health()
            .await
            .with_context(|| format!("Cardano backend {name} not answering"))?;
        Ok(connector)
    }
}

/// The backend the config chose, as one type.
pub enum Connector {
    Blockfrost(Blockfrost),
    #[cfg(feature = "utxorpc")]
    UtxoRpc(Box<UtxoRpc>),
    #[cfg(feature = "floe-devnet")]
    FloeDevnet(Box<floe_devnet::FloeDevnet>),
    #[cfg(feature = "node")]
    Node(Box<Node>),
    #[cfg(feature = "node")]
    KupoNode(Box<KupoNode>),
}

/// `$call` on whichever backend `$self` holds.
macro_rules! each {
    ($self:ident, $c:ident => $call:expr) => {
        match $self {
            Self::Blockfrost($c) => $call,
            #[cfg(feature = "utxorpc")]
            Self::UtxoRpc($c) => $call,
            #[cfg(feature = "floe-devnet")]
            Self::FloeDevnet($c) => $call,
            #[cfg(feature = "node")]
            Self::Node($c) => $call,
            #[cfg(feature = "node")]
            Self::KupoNode($c) => $call,
        }
    };
}

impl CardanoConnector for Connector {
    fn network(&self) -> Network {
        each!(self, c => c.network())
    }

    async fn health(&self) -> anyhow::Result<String> {
        each!(self, c => c.health().await)
    }

    async fn protocol_parameters(&self) -> anyhow::Result<ProtocolParameters> {
        each!(self, c => c.protocol_parameters().await)
    }

    async fn utxos_at(
        &self,
        payment: &Credential,
        delegation: Option<&Credential>,
    ) -> anyhow::Result<BTreeMap<Input, Output>> {
        each!(self, c => c.utxos_at(payment, delegation).await)
    }

    async fn submit(&self, transaction: &Transaction<ReadyForSigning>) -> anyhow::Result<()> {
        each!(self, c => c.submit(transaction).await)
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
