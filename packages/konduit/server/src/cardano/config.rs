use anyhow::Context;
use cardano_connector::CardanoConnector;
use cardano_connector_direct::Blockfrost;
use cardano_connector_node::{Config as NodeConfig, Node};
use cardano_connector_utxorpc::{
    Config as UtxoRpcConfig, UtxoRpc, ensure_network_matches, live_network,
};
use cardano_sdk::PublicNetwork;
use serde::Deserialize;
use std::path::PathBuf;

/// Which chain backend, and what it needs: `backend = "blockfrost"` (or `utxorpc`, `node`,
/// `kupo-node`), beside its own fields.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "backend", rename_all = "kebab-case")]
pub enum Config {
    /// blockfrost.io; the network follows from the project id.
    Blockfrost {
        project_id: String,
    },
    Utxorpc {
        uri: String,
        network: PublicNetwork,
    },
    Node {
        socket: PathBuf,
        #[serde(deserialize_with = "konduit_config::num::deserialize")]
        network_magic: u64,
    },
    KupoNode {
        socket: PathBuf,
        #[serde(deserialize_with = "konduit_config::num::deserialize")]
        network_magic: u64,
        #[serde(default = "Config::default_kupo_uri")]
        kupo_uri: String,
    },
}

impl Config {
    fn default_kupo_uri() -> String {
        "http://127.0.0.1:1443".to_string()
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Blockfrost { .. } => "blockfrost",
            Self::Utxorpc { .. } => "utxorpc",
            Self::Node { .. } => "node",
            Self::KupoNode { .. } => "kupo-node",
        }
    }

    /// Connects, and checks the backend answers.
    pub async fn build(&self) -> anyhow::Result<super::Cardano> {
        let name = self.name();
        let cardano = match self {
            Self::Blockfrost { project_id } => {
                super::Cardano::Blockfrost(Blockfrost::new(project_id.clone()))
            }
            Self::Utxorpc { uri, network } => {
                let client = UtxoRpc::connect(UtxoRpcConfig::new(uri.clone(), *network))
                    .await
                    .with_context(|| format!("connecting to {name} at {uri}"))?;
                let live = live_network(uri).await?;
                ensure_network_matches(*network, live, uri)?;
                super::Cardano::UtxoRpc(Box::new(client))
            }
            Self::Node {
                socket,
                network_magic,
            } => {
                let client = Node::connect(NodeConfig::new(socket.clone(), *network_magic))
                    .await
                    .with_context(|| format!("connecting to {name} at {}", socket.display()))?;
                super::Cardano::Node(Box::new(client))
            }
            Self::KupoNode {
                socket,
                network_magic,
                kupo_uri,
            } => {
                let node = NodeConfig::new(socket.clone(), *network_magic);
                let client = cardano_connector_kupo_node::KupoNode::connect(kupo_uri, node)
                    .await
                    .with_context(|| format!("connecting to {name} at {kupo_uri}"))?;
                super::Cardano::KupoNode(Box::new(client))
            }
        };
        cardano
            .health()
            .await
            .with_context(|| format!("Cardano backend {name} not answering"))?;
        Ok(cardano)
    }
}
