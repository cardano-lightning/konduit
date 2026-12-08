//! The consumer's L1: find our channels, and step them with a [`Queue`].
//!
//! This is the io side: it reads the clock and the chain, and signs and submits. Deciding what
//! goes in a tx is the queue's ([`konduit_tx2`] is sans-io).

use crate::{
    core::{
        Address, Channel, Credential, Hash, Input, KONDUIT_VALIDATOR, Keytag, NetworkId,
        NetworkParameters, Output, Tag, address::kind,
    },
    signer::Signer,
};
use anyhow::anyhow;
use cardano_connector::CardanoConnector;
use cardano_wallet::Wallet;
use konduit_core::{Constants, Duration, Stage, VerifyingKey};
use konduit_tx2::{
    Interval, Queue,
    queue::{BuildConfig, Settings, Utxos},
    step::Want,
};
use std::collections::BTreeMap;

/// A channel to open.
pub struct OpenIntent {
    pub tag: Tag,
    /// The adaptor's key.
    pub sub_vkey: VerifyingKey,
    pub close_period: Duration,
    pub amount: u64,
}

/// What to do with an opened channel of ours.
pub enum Intent {
    Add(u64),
    Close,
}

/// A submitted transaction, and the channels it touches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submission {
    pub txid: Hash<32>,
    /// The channels picked into it: stepped, and opened.
    pub keytags: Vec<Keytag>,
}

/// The channels the batch built as `txid` touches: stepped, and opened. Empty if `queue` has
/// no such batch in flight.
pub fn touched(queue: &Queue, txid: &Hash<32>) -> Vec<Keytag> {
    let Some((_, batch)) = queue.in_flight().find(|(id, _)| *id == txid) else {
        return vec![];
    };
    let stepped = batch.wants().keys().filter_map(|r| {
        let input = queue.resolve(r)?;
        Some(queue.channels().get(&input)?.keytag())
    });
    let mut keytags: Vec<Keytag> = stepped.chain(batch.opens().keys().cloned()).collect();
    keytags.sort();
    keytags.dedup();
    keytags
}

/// How L1 txs are made. Defaults suit the devnet and public networks alike.
#[derive(Debug, Clone)]
pub struct Tuning {
    /// How far either side of now a tx is valid. Short, because a node can only convert slots to
    /// time within its ledger horizon: on the devnet that is about a minute ahead of the tip, and a
    /// tx whose upper bound is past it is rejected with `PastHorizon`.
    pub window: Duration,
    pub build: BuildConfig,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            window: Duration::from_secs(30),
            build: BuildConfig::default(),
        }
    }
}

pub struct Client<'a, Connector: CardanoConnector> {
    connector: &'a Connector,
    tuning: Tuning,
}

impl<'a, Connector> Client<'a, Connector>
where
    Connector: CardanoConnector,
{
    pub fn new(connector: &'a Connector) -> Self {
        Self::with_tuning(connector, Tuning::default())
    }

    pub fn with_tuning(connector: &'a Connector, tuning: Tuning) -> Self {
        Client { connector, tuning }
    }

    /// Check the chain for opened channels whose consumer key is one of ours (`own`), regardless
    /// of the adaptor they're configured with. Each comes with the out-ref of the utxo it is in.
    pub async fn channels(
        &self,
        own: impl Fn(&VerifyingKey) -> bool,
        stake_credential: Option<&Credential>,
    ) -> anyhow::Result<impl Iterator<Item = (Input, Channel)>> {
        let utxos = all_utxos_at(
            self.connector,
            &KONDUIT_VALIDATOR.to_credential(),
            stake_credential,
        )
        .await?;
        Ok(utxos
            .filter_map(|(input, output)| Some((input, Channel::try_from(&output).ok()?)))
            .filter(move |(_, channel)| own(&channel.constants().add_vkey)))
    }

    /// Opens `opens`, applies `intents` to `consumer`'s opened channels by tag, and steps on
    /// whatever else of `consumer`'s the chain already allows: elapse a closed channel whose
    /// close period is up, end or expire a responded one.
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
    ) -> anyhow::Result<Submission> {
        let consumer_key = consumer.verifying_key();
        let mut queue = self
            .queue(wallet, stake_credential, script_deployment_address)
            .await?;
        queue.keep_if(|channel| channel.constants().add_vkey == consumer_key);

        for (input, channel) in queue.channels().clone() {
            let want = match channel.stage() {
                Stage::Opened(..) => match intents.get(&channel.constants().tag) {
                    Some(Intent::Add(amount)) => Want::Add { amount: *amount },
                    Some(Intent::Close) => Want::Close,
                    None => continue,
                },
                Stage::Closed(..) => Want::Elapse,
                Stage::Responded(_, pendings) if pendings.is_empty() => Want::End,
                Stage::Responded(..) => Want::Expire,
            };
            // A step the stage can't take now is not this tx's business.
            let _ = queue.propose_input(input, want);
        }
        for open in opens {
            let constants = Constants {
                tag: open.tag,
                add_vkey: consumer_key,
                sub_vkey: open.sub_vkey,
                close_period: open.close_period,
            };
            queue.add_open(Channel::new_open(None, constants, open.amount));
        }

        self.submit(queue, consumer, wallet).await
    }

    /// Adds `amount` lovelace to the channel of `consumer` with `tag`. Like [`Client::execute`],
    /// it steps on whatever else of `consumer`'s the chain allows.
    pub async fn add(
        &self,
        consumer: &impl Signer,
        wallet: &impl Wallet,
        stake_credential: Option<&Credential>,
        tag: &Tag,
        amount: u64,
        script_deployment_address: &Address<kind::Shelley>,
    ) -> anyhow::Result<Submission> {
        let consumer_key = consumer.verifying_key();
        let matching = self
            .channels(|key| key == &consumer_key, stake_credential)
            .await?
            .filter(|(_, channel)| &channel.constants().tag == tag)
            .count();
        match matching {
            0 => return Err(anyhow!("no channel of ours with tag {tag} to add to")),
            1 => {}
            many => return Err(anyhow!("{many} channels match tag {tag}; expected one")),
        }
        self.execute(
            consumer,
            wallet,
            stake_credential,
            vec![],
            BTreeMap::from([(tag.clone(), Intent::Add(amount))]),
            script_deployment_address,
        )
        .await
    }

    /// A queue viewing every konduit channel, whoever's, set up to be paid for by `wallet`.
    pub async fn queue(
        &self,
        wallet: &impl Wallet,
        stake_credential: Option<&Credential>,
        script_deployment_address: &Address<kind::Shelley>,
    ) -> anyhow::Result<Queue> {
        let network_parameters = NetworkParameters {
            network_id: NetworkId::from(self.connector.network()),
            protocol_parameters: self.connector.protocol_parameters().await?,
        };
        let reference_utxo = self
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
            });
        let view: Utxos = all_utxos_at(
            self.connector,
            &KONDUIT_VALIDATOR.to_credential(),
            stake_credential,
        )
        .await?
        .collect();

        let mut settings = Settings::new(network_parameters);
        settings.build_config = self.tuning.build.clone();
        settings.reference_utxo = reference_utxo;
        settings.change_address = Some(wallet.change_address().await?);
        let mut queue = Queue::new(settings);
        queue.replace_view(&view);
        Ok(queue)
    }

    /// Picks what's staged, builds it, has `wallet` and (if it must sign) `consumer` sign, and
    /// submits through the wallet.
    async fn submit(
        &self,
        mut queue: Queue,
        consumer: &impl Signer,
        wallet: &impl Wallet,
    ) -> anyhow::Result<Submission> {
        if !queue.has_staged() {
            return Err(anyhow!("nothing to do"));
        }
        queue
            .pick(window(self.tuning.window))
            .map_err(|e| match e {
                konduit_tx2::queue::BuildError::Empty => {
                    anyhow!("nothing to do: no staged step is possible yet")
                }
                e => e.into(),
            })?;
        let signers = queue.picked_signers();
        let (mut tx, wallet_vk) = self.build(&mut queue, wallet).await?;
        let consumer_vk: cardano_sdk::VerificationKey = consumer.verifying_key().into();
        if signers.contains(&consumer_vk) && consumer_vk != wallet_vk {
            let signature = consumer.sign(tx.id().as_ref()).await?;
            tx.add_witness(consumer_vk, cardano_sdk::Signature::from(signature));
        }
        let keytags = touched(&queue, &tx.id());
        let txid = wallet.submit(&tx).await?;
        Ok(Submission { txid, keytags })
    }

    /// Builds what `queue` has picked, paid for by `wallet`, which adds its witness; returns the
    /// tx and the wallet's key. Every other key in [`Queue::picked_signers`] (read it before
    /// this) is the caller's to add.
    pub async fn build(
        &self,
        queue: &mut Queue,
        wallet: &impl Wallet,
    ) -> anyhow::Result<(
        cardano_sdk::Transaction<cardano_sdk::transaction::state::ReadyForSigning>,
        cardano_sdk::VerificationKey,
    )> {
        let fuel = wallet
            .utxos(None)
            .await?
            .ok_or_else(|| anyhow!("the wallet has nothing to pay with"))?;
        // What it puts up against a failing script: enough to cover the fee, which the fee buffer
        // stands in for until the transaction is built.
        let collateral_amount = queue
            .settings()
            .network_parameters
            .protocol_parameters
            .minimum_collateral(queue.settings().build_config.fee_buffer);
        let collateral = if queue.picked_wills().is_empty() {
            Utxos::new()
        } else {
            wallet.collateral(collateral_amount).await?.ok_or_else(|| {
                anyhow!(
                    "the wallet has no collateral to put up: it needs ada-only UTxOs worth {collateral_amount} lovelace"
                )
            })?
        };
        let mut tx = queue.build(&fuel, &collateral)?;

        // A witness doesn't change the transaction's id, so every signer signs the same bytes.
        let (wallet_vk, wallet_signature) = wallet.sign_tx(&tx).await?;
        tx.add_witness(wallet_vk, wallet_signature);
        Ok((tx, wallet_vk))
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

/// Valid from `half` ago until `half` from now (see [`Tuning::window`]). `web_time`, not
/// `std::time`: the latter panics in the browser.
pub fn window(half: Duration) -> Interval {
    let now = web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .unwrap_or_default();
    Interval::around(Duration(now), half, half)
}
