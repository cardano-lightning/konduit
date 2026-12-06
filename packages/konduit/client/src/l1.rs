use crate::{
    core::{
        Address, Bounds, Channel, Credential, Hash, Input, KONDUIT_VALIDATOR, NetworkId,
        NetworkParameters, Output, Tag,
        address::kind,
        consumer::{self, Intent, OpenIntent},
    },
    signer::Signer,
};
use anyhow::anyhow;
use cardano_connector::CardanoConnector;
use cardano_sdk::{ShelleySlotConfig, Slot};
use cardano_wallet::Wallet;
use konduit_core::VerifyingKey;
use konduit_tx::{ChannelUtxo, Utxos, from_signature, from_verifying_key};
use std::collections::BTreeMap;

pub struct Client<'a, Connector: CardanoConnector> {
    connector: &'a Connector,
}

impl<'a, Connector> Client<'a, Connector>
where
    Connector: CardanoConnector,
{
    pub fn new(connector: &'a Connector) -> Self {
        Client { connector }
    }

    /// Check the chain for opened channels whose consumer key is one of ours (`own`), regardless
    /// of the adaptor they're configured with.
    pub async fn channels(
        &self,
        own: impl Fn(&VerifyingKey) -> bool,
        stake_credential: Option<&Credential>,
    ) -> anyhow::Result<impl Iterator<Item = Channel>> {
        let utxos_konduit = all_utxos_at(
            self.connector,
            &KONDUIT_VALIDATOR.to_credential(),
            stake_credential,
        )
        .await?;

        let consumer_channels = utxos_konduit
            .into_iter()
            .filter_map(|u| ChannelUtxo::try_from(u).ok())
            .filter(move |u| own(&u.data().constants().add_vkey))
            .map(|u| u.data().to_owned());
        Ok(consumer_channels)
    }

    /// Execute the given intents on any compatible channel owned by `consumer`.
    ///
    /// `wallet` pays for it, and has nothing to do with `consumer` (though it may be the same
    /// key): it supplies the fuel, the collateral and the change address, adds its own witness,
    /// and submits. `consumer` only adds the witness for its channels.
    pub async fn execute(
        &self,
        consumer: &impl Signer,
        wallet: &impl Wallet,
        stake_credential: Option<&Credential>,
        opens: Vec<OpenIntent>,
        intents: BTreeMap<Tag, Intent>,
        script_deployment_address: &Address<kind::Shelley>,
    ) -> anyhow::Result<Hash<32>> {
        let network_parameters = NetworkParameters {
            network_id: NetworkId::from(self.connector.network()),
            protocol_parameters: self.connector.protocol_parameters().await?,
        };

        let consumer_vk = from_verifying_key(consumer.verifying_key());

        let utxos_script_ref = self
            .connector
            .utxos_at(
                &script_deployment_address.payment(),
                script_deployment_address.delegation().as_ref(),
            )
            .await?;

        let utxos_konduit = all_utxos_at(
            self.connector,
            &KONDUIT_VALIDATOR.to_credential(),
            stake_credential,
        )
        .await?
        .collect::<Vec<_>>();

        if opens.is_empty() && utxos_konduit.is_empty() {
            return Err(anyhow!("nothing to do"));
        }

        let fuel = wallet
            .utxos(None)
            .await?
            .ok_or_else(|| anyhow!("the wallet has nothing to pay with"))?;
        // What it puts up against a failing script: enough to cover the fee, which the fee buffer
        // stands in for until the transaction is built.
        let collateral_amount = network_parameters
            .protocol_parameters
            .minimum_collateral(konduit_tx::tx::FEE_BUFFER);
        let collateral = wallet.collateral(collateral_amount).await?.ok_or_else(|| {
            anyhow!(
                "the wallet has no collateral to put up: it needs ada-only UTxOs worth {collateral_amount} lovelace"
            )
        })?;
        let change_address = wallet.change_address().await?;

        let channels_and_script: Utxos = std::iter::empty()
            .chain(utxos_script_ref)
            .chain(utxos_konduit)
            .collect();

        let mut tx = consumer::tx_with(
            &network_parameters,
            &consumer_vk,
            change_address,
            &fuel,
            &collateral,
            opens,
            intents,
            &channels_and_script,
            Bounds::around_now(
                &ShelleySlotConfig::from(&network_parameters.protocol_parameters),
                Slot::new(Bounds::MARGIN_SLOTS),
            ),
        )?;

        // A witness doesn't change the transaction's id, so both sign the same bytes.
        let (wallet_vk, wallet_signature) = wallet.sign_tx(&tx).await?;
        tx.add_witness(wallet_vk, wallet_signature);
        if wallet_vk != consumer_vk {
            let signature = consumer.sign(tx.id().as_ref()).await?;
            tx.add_witness(consumer_vk, from_signature(signature));
        }

        Ok(wallet.submit(&tx).await?)
    }
}

/// A version of 'utxos_at' that fetches utxos at the payment credential, without delegation
/// credentials and with delegation credentials if set.
async fn all_utxos_at<Connector: CardanoConnector>(
    connector: &Connector,
    payment_credential: &Credential,
    stake_credential_opt: Option<&Credential>,
) -> anyhow::Result<impl Iterator<Item = (Input, Output)> + use<Connector>> {
    Ok(connector
        .utxos_at(payment_credential, None)
        .await?
        .into_iter()
        .chain(if let Some(stake_credential) = stake_credential_opt {
            connector
                .utxos_at(payment_credential, Some(stake_credential))
                .await?
        } else {
            BTreeMap::new()
        }))
}

/// How far either side of now the transaction is valid. Short, because a node can only convert
/// slots to time within its ledger horizon: on the devnet that is about a minute ahead of the tip,
/// and a tx whose upper bound is past it is rejected with `PastHorizon`.
const WINDOW_SECS: u64 = 30;

impl<'a, Connector> Client<'a, Connector>
where
    Connector: CardanoConnector,
{
    /// Adds `amount` lovelace to the channel of `consumer` with `tag`, built the `konduit-tx2`
    /// way: scan the chain for channels, stage a `Want::Add` against the one we mean, then build
    /// from the staged tx. Nothing here is interactive.
    ///
    /// `wallet` pays (fuel, collateral, change) and submits; `consumer` adds the witness for the
    /// channel. They may be the same key.
    pub async fn add(
        &self,
        consumer: &impl Signer,
        wallet: &impl Wallet,
        stake_credential: Option<&Credential>,
        tag: &Tag,
        amount: u64,
        script_deployment_address: &Address<kind::Shelley>,
    ) -> anyhow::Result<Hash<32>> {
        use konduit_tx2::{Channel as Channel2, NetworkParameters as Params, StagedTx, step::Want};

        let network_id = NetworkId::from(self.connector.network());
        let params = Params {
            network_id,
            protocol_parameters: self.connector.protocol_parameters().await?,
        };
        let consumer_key = consumer.verifying_key();

        // What is on chain: the channels, and the reference script they are spent with.
        let utxos: BTreeMap<Input, Output> = all_utxos_at(
            self.connector,
            &KONDUIT_VALIDATOR.to_credential(),
            stake_credential,
        )
        .await?
        .collect();
        let reference = self
            .connector
            .utxos_at(
                &script_deployment_address.payment(),
                script_deployment_address.delegation().as_ref(),
            )
            .await?
            .into_iter()
            .find(|(_, output)| {
                output
                    .script()
                    .is_some_and(|s| Hash::<28>::from(s) == KONDUIT_VALIDATOR.hash)
            })
            .ok_or_else(|| anyhow!("no konduit reference script at {script_deployment_address}"))?;

        let channels: BTreeMap<Input, Channel2> = utxos
            .iter()
            .filter_map(|(input, output)| {
                Channel2::try_from(output).ok().map(|c| (input.clone(), c))
            })
            .filter(|(_, c)| c.constants().add_vkey == consumer_key && &c.constants().tag == tag)
            .collect();
        let input = match channels.keys().collect::<Vec<_>>().as_slice() {
            [] => return Err(anyhow!("no channel of ours with tag {tag} to add to")),
            [one] => (*one).clone(),
            many => {
                return Err(anyhow!(
                    "{} channels match tag {tag}; expected one",
                    many.len()
                ));
            }
        };

        let mut staged = StagedTx::new(network_id, window(), channels);
        staged.want(input, Want::Add { amount })?;
        let signers = staged.signers();

        let fuel = wallet
            .utxos(None)
            .await?
            .ok_or_else(|| anyhow!("the wallet has nothing to pay with"))?;
        let change_address = wallet.change_address().await?;
        let mut tx = staged.build(&utxos, &params, Some(&reference), change_address, &fuel)?;

        // A witness doesn't change the transaction's id, so both sign the same bytes.
        let (wallet_vk, wallet_signature) = wallet.sign_tx(&tx).await?;
        tx.add_witness(wallet_vk, wallet_signature);
        let consumer_vk = from_verifying_key(consumer_key);
        if wallet_vk != consumer_vk && signers.contains(&consumer_vk) {
            let signature = consumer.sign(tx.id().as_ref()).await?;
            tx.add_witness(consumer_vk, from_signature(signature));
        }

        Ok(wallet.submit(&tx).await?)
    }
}

/// Valid from `WINDOW_SECS` ago until `WINDOW_SECS` from now.
fn window() -> konduit_tx2::Interval {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    konduit_tx2::Interval {
        lower: Some(konduit_core::Duration::from_secs(
            now.saturating_sub(WINDOW_SECS),
        )),
        upper: Some(konduit_core::Duration::from_secs(now + WINDOW_SECS)),
    }
}
