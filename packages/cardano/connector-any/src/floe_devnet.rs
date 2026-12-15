//! Floe v0.1.2 HTTP transport, with parameters from the local Amaru seed.
//! This is intentionally not a connector for public networks or mutable
//! protocol parameters: Floe cannot query them from the live ledger.

use anyhow::{Context, ensure};
use cardano_connector::CardanoConnector;
use cardano_sdk::{
    Address, Credential, Hash, Input, Milliseconds, Network, Output, PlutusScript, PlutusVersion,
    PosixMilliseconds, ProtocolParameters, Transaction, Value,
    address::kind,
    cbor::{self, ToCbor},
    transaction::state::ReadyForSigning,
};
use num::rational::Ratio;
use reqwest::{Client, Url, header};
use serde::Deserialize;
use serde_json::json;
use std::{collections::BTreeMap, net::IpAddr, path::Path, time::Duration};

pub const NETWORK: Network = Network::new(42);

pub struct FloeDevnet {
    client: Client,
    uri: Url,
    params: ProtocolParameters,
    genesis: Genesis,
}

impl FloeDevnet {
    pub fn new(uri: &str, path: &Path) -> anyhow::Result<Self> {
        let uri = Url::parse(uri).context("invalid Floe URI")?;
        let ip = match uri.host() {
            Some(url) => url
                .to_string()
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .ok(),
            None => None,
        };
        ensure!(
            uri.scheme() == "http" && ip.is_some_and(|ip| ip.is_loopback()),
            "floe-devnet requires a loopback HTTP URI"
        );
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let profile: Profile = serde_json::from_slice(&bytes)
            .with_context(|| format!("decoding {}", path.display()))?;
        let params = profile.parameters()?;
        Ok(Self {
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(10))
                .build()?,
            uri,
            params,
            genesis: profile.genesis_output,
        })
    }

    async fn post(
        &self,
        path: &str,
        mime: &str,
        body: impl Into<reqwest::Body>,
    ) -> anyhow::Result<reqwest::Response> {
        let url = self.uri.join(path)?;
        let response = self
            .client
            .post(url.clone())
            .header(header::ACCEPT, "application/json")
            .header(header::CONTENT_TYPE, mime)
            .body(body)
            .send()
            .await
            .with_context(|| format!("Floe request to {url}"))?;
        let status = response.status();
        ensure!(
            status.is_success(),
            "Floe {url}: {status}: {}",
            response.text().await.unwrap_or_default()
        );
        Ok(response)
    }

    async fn query(&self, path: &str, body: serde_json::Value) -> anyhow::Result<Page> {
        self.post(path, "application/json", body.to_string())
            .await?
            .json()
            .await
            .with_context(|| format!("decoding Floe {path}"))
    }
}

impl CardanoConnector for FloeDevnet {
    fn network(&self) -> Network {
        NETWORK
    }

    async fn health(&self) -> anyhow::Result<String> {
        let genesis = &self.genesis;
        let page = self
            .query(
                "/query/read-utxos",
                json!({"keys": [{"hash": genesis.transaction_id, "index": genesis.index}]}),
            )
            .await?;
        ensure!(
            page.items.iter().any(|item| {
                item.txo_ref.hash == genesis.transaction_id
                    && item.txo_ref.index == genesis.index
                    && item.output.address == genesis.address
                    && item.output.coin == genesis.lovelace
            }),
            "Floe does not know the genesis output from this Amaru devnet profile"
        );
        Ok(format!("Floe connected to Amaru devnet at {}", self.uri))
    }

    async fn protocol_parameters(&self) -> anyhow::Result<ProtocolParameters> {
        Ok(self.params.clone())
    }

    async fn utxos_at(
        &self,
        payment: &Credential,
        delegation: Option<&Credential>,
    ) -> anyhow::Result<BTreeMap<Input, Output>> {
        let pay_hash = hex::encode(<[u8; 28]>::from(payment));
        let mut result = BTreeMap::new();
        let mut cursor = None;
        loop {
            let page = self
                .query(
                    "/query/search-utxos",
                    json!({"pay_hash": pay_hash, "start_token": cursor, "max_items": 100}),
                )
                .await?;
            for item in page.items {
                if item.spent_by.is_some() {
                    continue;
                }
                let address = item.output.address.parse::<Address<kind::Any>>()?;
                if !address.as_shelley().is_some_and(|addr| {
                    addr.payment() == *payment
                        && delegation.is_none_or(|stake| addr.delegation().as_ref() == Some(stake))
                }) {
                    continue;
                }
                let input = Input::new(hash::<32>(&item.txo_ref.hash)?, item.txo_ref.index);
                result.insert(input, item.output.into_output(address)?);
            }
            let Some(next) = page.next_token else {
                return Ok(result);
            };
            ensure!(
                cursor.as_ref() != Some(&next),
                "Floe repeated a UTxO cursor"
            );
            cursor = Some(next);
        }
    }

    async fn submit(&self, tx: &Transaction<ReadyForSigning>) -> anyhow::Result<()> {
        self.post("/submit/submit-tx", "application/cbor", tx.to_cbor())
            .await?;
        Ok(())
    }
}

#[derive(Deserialize)]
struct Profile {
    devnet_profile_version: u64,
    network: String,
    global_parameters: Globals,
    era: Era,
    protocol_parameters: Params,
    genesis_output: Genesis,
}

impl Profile {
    fn parameters(&self) -> anyhow::Result<ProtocolParameters> {
        ensure!(
            self.devnet_profile_version == 2 && self.network == "testnet_42",
            "expected a v2 Amaru testnet_42 profile"
        );
        let p = &self.protocol_parameters;
        ensure!(
            self.era.name == "Conway" && self.era.slot_length_ms > 0,
            "expected a single Conway era with a positive slot length"
        );
        ensure!(
            p.protocol_version == "12.0" && p.cost_models.plutus_v3.len() >= 297,
            "expected protocol 12 with the full Plutus V3 cost model"
        );
        let ref_fee = p.min_fee_ref_script_lovelace_per_byte.ratio()?;
        ensure!(ref_fee.is_integer(), "fractional reference-script base fee");
        ensure!(
            p.ref_script_cost_stride > 0,
            "zero reference-script fee stride"
        );
        Ok(ProtocolParameters::default()
            .with_start_time(PosixMilliseconds::new(self.global_parameters.system_start))
            .with_slot_length_ms(Milliseconds::new(self.era.slot_length_ms))
            .with_fee_per_byte(p.min_fee_a)
            .with_fee_constant(p.min_fee_b)
            .with_collateral_coefficient(p.collateral_percentage as f64 / 100.0)
            .with_execution_price_mem(p.prices.mem_price.decimal()?)
            .with_execution_price_cpu(p.prices.step_price.decimal()?)
            .with_referenced_scripts_base_fee_per_byte(ref_fee.to_integer())
            .with_referenced_scripts_fee_multiplier(p.ref_script_cost_multiplier.ratio()?)
            .with_referenced_scripts_fee_step_size(p.ref_script_cost_stride)
            .with_plutus_v3_cost_model(p.cost_models.plutus_v3.clone()))
    }
}

#[derive(Deserialize)]
struct Globals {
    system_start: u64,
}

#[derive(Deserialize)]
struct Era {
    name: String,
    slot_length_ms: u64,
}

#[derive(Deserialize)]
struct Params {
    protocol_version: String,
    min_fee_a: u64,
    min_fee_b: u64,
    collateral_percentage: u64,
    prices: Prices,
    min_fee_ref_script_lovelace_per_byte: Fraction,
    ref_script_cost_multiplier: Fraction,
    ref_script_cost_stride: u64,
    cost_models: CostModels,
}

#[derive(Deserialize)]
struct Prices {
    mem_price: Fraction,
    step_price: Fraction,
}

#[derive(Deserialize)]
struct Fraction {
    numerator: u64,
    denominator: u64,
}

impl Fraction {
    fn ratio(&self) -> anyhow::Result<Ratio<u64>> {
        ensure!(self.denominator != 0, "zero protocol parameter denominator");
        Ok(Ratio::new(self.numerator, self.denominator))
    }

    fn decimal(&self) -> anyhow::Result<f64> {
        let ratio = self.ratio()?;
        Ok(*ratio.numer() as f64 / *ratio.denom() as f64)
    }
}

#[derive(Deserialize)]
struct CostModels {
    plutus_v3: Vec<i64>,
}

#[derive(Deserialize)]
struct Genesis {
    transaction_id: String,
    index: u64,
    address: String,
    lovelace: u64,
}

#[derive(Deserialize)]
struct Page {
    items: Vec<Utxo>,
    next_token: Option<String>,
}

#[derive(Deserialize)]
struct Utxo {
    txo_ref: TxoRef,
    output: TxOutput,
    spent_by: Option<String>,
}

#[derive(Deserialize)]
struct TxoRef {
    hash: String,
    index: u64,
}

#[derive(Deserialize)]
struct TxOutput {
    address: String,
    coin: u64,
    assets: Vec<Multiasset>,
    datum: Option<Datum>,
    script: Option<Script>,
}

#[derive(Deserialize)]
struct Multiasset {
    policy_id: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    quantity: u64,
}

#[derive(Deserialize)]
struct Datum {
    hash: String,
    original_cbor: Option<String>,
}

#[derive(Deserialize)]
struct Script {
    lang: String,
    cbor: String,
}

impl TxOutput {
    fn into_output(self, address: Address<kind::Any>) -> anyhow::Result<Output> {
        let mut assets = Vec::new();
        for group in self.assets {
            let mut amounts = Vec::new();
            for asset in group.assets {
                amounts.push((hex::decode(asset.name)?, asset.quantity));
            }
            assets.push((hash::<28>(&group.policy_id)?, amounts));
        }
        let mut output = Output::new(address, Value::new(self.coin).with_assets(assets));
        if let Some(datum) = self.datum {
            output = if let Some(cbor) = datum.original_cbor {
                output.with_datum(cbor::decode(&hex::decode(cbor)?)?)
            } else {
                output.with_datum_hash(hash::<32>(&datum.hash)?)
            };
        }
        if let Some(script) = self.script {
            let version = match script.lang.as_str() {
                "plutus_v1" => PlutusVersion::V1,
                "plutus_v2" => PlutusVersion::V2,
                "plutus_v3" => PlutusVersion::V3,
                other => anyhow::bail!("unsupported Floe reference script language {other}"),
            };
            output =
                output.with_plutus_script(PlutusScript::new(version, hex::decode(script.cbor)?));
        }
        Ok(output)
    }
}

fn hash<const N: usize>(value: &str) -> anyhow::Result<Hash<N>> {
    let mut bytes = [0; N];
    hex::decode_to_slice(value, &mut bytes)?;
    Ok(Hash::from(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cardano_sdk::Slot;

    fn profile() -> Profile {
        serde_json::from_value(json!({
            "devnet_profile_version": 2,
            "network": "testnet_42",
            "global_parameters": { "system_start": 1_700_000_000_000_u64 },
            "era": { "name": "Conway", "slot_length_ms": 1_000 },
            "protocol_parameters": {
                "protocol_version": "12.0",
                "min_fee_a": 44,
                "min_fee_b": 155381,
                "collateral_percentage": 150,
                "prices": {
                    "mem_price": { "numerator": 577, "denominator": 10000 },
                    "step_price": { "numerator": 721, "denominator": 10000000 }
                },
                "min_fee_ref_script_lovelace_per_byte": { "numerator": 15, "denominator": 1 },
                "ref_script_cost_multiplier": { "numerator": 6, "denominator": 5 },
                "ref_script_cost_stride": 25600,
                "cost_models": { "plutus_v3": vec![0; 350] }
            },
            "genesis_output": {
                "transaction_id": "00".repeat(32), "index": 0,
                "address": "unused-by-parameter-tests", "lovelace": 10_000_000
            }
        }))
        .unwrap()
    }

    #[test]
    fn maps_amaru_time_and_v3_cost_model() {
        let params = profile().parameters().unwrap();
        assert_eq!(
            params.slot_to_posix(Slot::new(713)).as_millis(),
            1_700_000_713_000
        );
        assert_eq!(params.plutus_v3_cost_model().len(), 350);
    }

    #[test]
    fn rejects_incompatible_profiles() {
        let mut p = profile();
        p.protocol_parameters.cost_models.plutus_v3.truncate(251);
        assert!(p.parameters().is_err());
        p = profile();
        p.network = "mainnet".into();
        assert!(p.parameters().is_err());
        p = profile();
        p.protocol_parameters.prices.mem_price.denominator = 0;
        assert!(p.parameters().is_err());
    }

    #[test]
    fn disallows_nonlocal_floe_endpoints() {
        let result = FloeDevnet::new("http://example.org", Path::new("does-not-exist"));
        assert!(result.err().unwrap().to_string().contains("loopback"));
    }
}
