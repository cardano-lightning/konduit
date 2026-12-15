use crate::config::connector::{
    Blockfrost as BlockfrostConfig, Connector as ConnectorConfig, KupoNode as KupoNodeConfig,
    Node as NodeConfig, UtxoRpc as UtxoRpcConfig,
};
use anyhow::{Context, anyhow};
use cardano_connector::CardanoConnector;
pub use cardano_connector_any::Connector;
use cardano_connector_direct::Blockfrost;
use cardano_connector_node::{Config as NodeRuntimeConfig, Node as NodeBackend};
use cardano_connector_utxorpc::{
    Config as UtxoRpcRuntimeConfig, UtxoRpc, ensure_network_matches, live_network,
};
use std::path::PathBuf;

pub async fn from_config(config: &ConnectorConfig) -> anyhow::Result<Connector> {
    match config {
        ConnectorConfig::Blockfrost(config) => new_blockfrost(config),
        ConnectorConfig::UtxoRpc(config) => new_utxorpc(config).await,
        ConnectorConfig::Node(config) => new_node(config).await,
        ConnectorConfig::KupoNode(config) => new_kupo_node(config).await,
        ConnectorConfig::FloeDevnet(config) => {
            cardano_connector_any::Config::FloeDevnet {
                uri: config.uri.clone(),
                profile: config.profile.clone(),
            }
            .connect()
            .await
        }
    }
}

fn new_blockfrost(config: &BlockfrostConfig) -> anyhow::Result<Connector> {
    let project_id = validated_blockfrost_project_id(config)?;

    Ok(Connector::Blockfrost(Blockfrost::new(
        project_id.to_string(),
    )))
}

async fn new_utxorpc(config: &UtxoRpcConfig) -> anyhow::Result<Connector> {
    let endpoint = config
        .uri
        .as_deref()
        .ok_or_else(|| anyhow!("Cardano backend utxorpc requires KONDUIT_UTXORPC_URI"))?;

    let runtime_config = UtxoRpcRuntimeConfig::new(endpoint.to_string(), config.network);
    let connector = UtxoRpc::connect(runtime_config.clone())
        .await
        .with_context(|| format!("failed to initialize UTxO RPC backend at {endpoint}"))?;

    connector
        .health()
        .await
        .with_context(|| format!("failed to reach UTxO RPC backend at {endpoint}"))?;

    let live = live_network(endpoint).await?;
    ensure_network_matches(config.network, live, endpoint)?;

    Ok(Connector::UtxoRpc(Box::new(connector)))
}

async fn new_node(config: &NodeConfig) -> anyhow::Result<Connector> {
    let socket = &config.socket;
    let magic = u64::from(config.network);

    let runtime_config = NodeRuntimeConfig::new(PathBuf::from(socket), magic);
    let connector = NodeBackend::connect(runtime_config)
        .await
        .with_context(|| {
            format!("failed to connect to local Cardano node at {socket} (network magic {magic})")
        })?;

    connector
        .health()
        .await
        .with_context(|| format!("failed to reach local Cardano node at {socket}"))?;

    Ok(Connector::Node(Box::new(connector)))
}

async fn new_kupo_node(config: &KupoNodeConfig) -> anyhow::Result<Connector> {
    let magic = u64::from(config.network);
    let node_config = NodeRuntimeConfig::new(PathBuf::from(&config.socket), magic);
    let connector = cardano_connector_kupo_node::KupoNode::connect(&config.kupo_uri, node_config)
        .await
        .with_context(|| {
            format!(
                "failed to connect Kupo + node backend at {}",
                config.kupo_uri
            )
        })?;
    Ok(Connector::KupoNode(Box::new(connector)))
}

fn validated_blockfrost_project_id(config: &BlockfrostConfig) -> anyhow::Result<&str> {
    let project_id = config.project_id.as_deref().ok_or_else(|| {
        anyhow!("Cardano backend blockfrost requires KONDUIT_BLOCKFROST_PROJECT_ID")
    })?;

    if let Some(inferred_network) = config.inferred_network()? {
        ensure_network_matches(config.network, inferred_network, "blockfrost project id")?;
    }

    Ok(project_id)
}

#[cfg(test)]
mod tests {
    use super::{from_config, validated_blockfrost_project_id};
    use crate::config::connector::{Blockfrost, Connector as ConnectorConfig, Node, UtxoRpc};
    use cardano_sdk::PublicNetwork;

    #[test]
    fn blockfrost_config_without_project_id_is_not_runnable() {
        let config = ConnectorConfig::Blockfrost(Blockfrost {
            network: PublicNetwork::Mainnet,
            project_id: None,
        });

        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let error = match runtime.block_on(from_config(&config)) {
            Ok(_) => panic!("missing project id should fail"),
            Err(error) => error,
        };

        assert!(error.to_string().contains("KONDUIT_BLOCKFROST_PROJECT_ID"));
    }

    #[test]
    fn utxorpc_config_without_uri_is_not_runnable() {
        let config = ConnectorConfig::UtxoRpc(UtxoRpc {
            network: PublicNetwork::Preview,
            uri: None,
        });

        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let error = match runtime.block_on(from_config(&config)) {
            Ok(_) => panic!("missing URI should fail"),
            Err(error) => error,
        };

        assert!(error.to_string().contains("KONDUIT_UTXORPC_URI"));
    }

    #[test]
    fn node_config_attempts_to_connect() {
        let config = ConnectorConfig::Node(Node {
            network: PublicNetwork::Preprod.into(),
            socket: "/tmp/node.socket".to_string(),
        });

        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let error = match runtime.block_on(from_config(&config)) {
            Ok(_) => panic!("unreachable socket should fail"),
            Err(error) => error,
        };

        let message = error.to_string();
        assert!(
            !message.contains("KONDUIT_NODE_SOCKET"),
            "socket validation moved to env::connector; got: {message}"
        );
        assert!(
            !message.contains("KONDUIT_NODE_NETWORK_MAGIC"),
            "network_magic is now derived from network; got: {message}"
        );
    }

    #[test]
    fn blockfrost_network_mismatch_is_rejected_before_runtime_use() {
        let config = ConnectorConfig::Blockfrost(Blockfrost {
            network: PublicNetwork::Preview,
            project_id: Some("preprod12345".to_string()),
        });

        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let error = match runtime.block_on(from_config(&config)) {
            Ok(_) => panic!("network mismatch should fail"),
            Err(error) => error,
        };

        assert!(error.to_string().contains("does not match"));
    }

    #[test]
    fn blockfrost_validation_accepts_matching_project_id() {
        let config = Blockfrost {
            network: PublicNetwork::Preview,
            project_id: Some("preview12345".to_string()),
        };

        let project_id = validated_blockfrost_project_id(&config)
            .expect("matching Blockfrost config should validate");

        assert_eq!(project_id, "preview12345");
    }
}
