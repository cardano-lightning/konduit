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
    step::{Can, Want},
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

/// A step the consumer takes on a channel of ours: one [`Want`] each, named as tx2 names it.
/// The adaptor's steps (sub, respond, unlock) are not here: they need the consumer's receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Intent {
    /// Lovelace, on top of what it locks. Opened only.
    #[n(0)]
    Add(#[n(0)] u64),
    /// Opened only.
    #[n(1)]
    Close,
    /// Closed, once its close period is up: take it all back.
    #[n(2)]
    Elapse,
    /// Responded with nothing pending: take the rest.
    #[n(3)]
    End,
    /// Responded, once a pending cheque has timed out.
    #[n(4)]
    Expire,
}

impl Intent {
    pub fn want(self) -> Want {
        match self {
            Intent::Add(amount) => Want::Add { amount },
            Intent::Close => Want::Close,
            Intent::Elapse => Want::Elapse,
            Intent::End => Want::End,
            Intent::Expire => Want::Expire,
        }
    }

    /// As the CLI names it: `add`, `close`, `elapse`, `end`, `expire`.
    pub fn label(self) -> &'static str {
        match self {
            Intent::Add(_) => "add",
            Intent::Close => "close",
            Intent::Elapse => "elapse",
            Intent::End => "end",
            Intent::Expire => "expire",
        }
    }
}

/// Why an intent wasn't staged.
#[derive(Debug, thiserror::Error)]
pub enum StageError {
    #[error("no channel of ours with tag {0}")]
    NoChannel(Tag),
    #[error("{count} channels of ours have tag {tag}; expected one")]
    Ambiguous { tag: Tag, count: usize },
    /// The channel's stage can never take it.
    #[error("channel {keytag}: can't {}: it is {stage}", intent.label())]
    Refused {
        keytag: Keytag,
        intent: Intent,
        stage: String,
        /// What the consumer can do instead, now or later.
        can: Vec<Can>,
    },
}

/// What a consumer can do with a channel in `stage` holding `amount`: [`Can::of`], less the
/// adaptor's steps.
pub fn consumer_can(stage: &Stage, amount: u64) -> Vec<Can> {
    let mut can = Can::of(stage, amount);
    can.retain(|can| !can.is_adaptor());
    can
}

/// Stages exactly `opens` and `intents` (by tag, on `consumer`'s channels in `queue`'s view),
/// and nothing else. Sans-io. A step the channel's stage can never take is refused; a time
/// bound is the pick's business.
pub fn stage(
    queue: &mut Queue,
    consumer: &VerifyingKey,
    opens: Vec<OpenIntent>,
    intents: &BTreeMap<Tag, Intent>,
) -> Result<(), StageError> {
    for (tag, intent) in intents {
        let ours: Vec<(Input, Channel)> = queue
            .channels()
            .iter()
            .filter(|(_, c)| c.constants().add_vkey == *consumer && &c.constants().tag == tag)
            .map(|(i, c)| (i.clone(), c.clone()))
            .collect();
        let (_, channel) = match ours.as_slice() {
            [] => return Err(StageError::NoChannel(tag.clone())),
            [one] => one.clone(),
            many => {
                return Err(StageError::Ambiguous {
                    tag: tag.clone(),
                    count: many.len(),
                });
            }
        };
        queue
            .propose_keytag(channel.keytag(), intent.want())
            .map_err(|_| StageError::Refused {
                keytag: channel.keytag(),
                intent: *intent,
                stage: channel.stage().label().to_string(),
                can: consumer_can(channel.stage(), channel.amount()),
            })?;
    }
    for open in opens {
        let constants = Constants {
            tag: open.tag,
            add_vkey: *consumer,
            sub_vkey: open.sub_vkey,
            close_period: open.close_period,
        };
        queue.add_open(Channel::new_open(None, constants, open.amount));
    }
    Ok(())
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

    /// Opens `opens` and applies `intents` to `consumer`'s channels by tag: exactly that,
    /// nothing else of `consumer`'s is stepped ([`stage`]).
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
        stage(&mut queue, &consumer_key, opens, &intents)?;
        self.submit(queue, consumer, wallet).await
    }

    /// Adds `amount` lovelace to the channel of `consumer` with `tag`, and nothing else.
    pub async fn add(
        &self,
        consumer: &impl Signer,
        wallet: &impl Wallet,
        stake_credential: Option<&Credential>,
        tag: &Tag,
        amount: u64,
        script_deployment_address: &Address<kind::Shelley>,
    ) -> anyhow::Result<Submission> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use konduit_core::Stage;
    use konduit_tx2::fixtures;

    /// A queue viewing our channels 1 (opened), 2 (closed, period up) and 3 (responded,
    /// nothing pending): before T21, any tx of ours would have stepped 2 and 3 as well.
    fn queue() -> Queue {
        let channels = [
            fixtures::channel(1, 10_000_000, Stage::Opened(0, vec![])),
            fixtures::channel(
                2,
                10_000_000,
                Stage::Closed(0, vec![], Duration::from_secs(1)),
            ),
            fixtures::channel(3, 10_000_000, Stage::Responded(0, vec![])),
        ];
        let view: Utxos = channels
            .iter()
            .enumerate()
            .map(|(n, c)| (fixtures::input(n as u8 + 1, 0), fixtures::output(c)))
            .collect();
        let mut queue = Queue::new(Settings::new(fixtures::network_parameters()));
        queue.replace_view(&view);
        queue
    }

    fn tag(n: u8) -> Tag {
        fixtures::constants(n).tag
    }

    fn consumer() -> VerifyingKey {
        fixtures::vk(fixtures::CONSUMER)
    }

    #[test]
    fn only_the_intent_is_staged() {
        let mut queue = queue();
        stage(
            &mut queue,
            &consumer(),
            vec![],
            &BTreeMap::from([(tag(1), Intent::Close)]),
        )
        .unwrap();
        let wants: Vec<_> = queue.wants().values().cloned().collect();
        assert_eq!(wants, [Want::Close], "channels 2 and 3 are left alone");
        assert!(queue.opens().is_empty());
    }

    #[test]
    fn each_step_is_its_own_intent() {
        let mut queue = queue();
        let intents = BTreeMap::from([(tag(2), Intent::Elapse), (tag(3), Intent::End)]);
        stage(&mut queue, &consumer(), vec![], &intents).unwrap();
        let mut wants: Vec<_> = queue.wants().values().map(Want::label).collect();
        wants.sort();
        assert_eq!(wants, ["Elapse", "End"]);
    }

    #[test]
    fn an_open_stages_only_the_open() {
        let mut queue = queue();
        let open = OpenIntent {
            tag: tag(9),
            sub_vkey: fixtures::vk(fixtures::ADAPTOR),
            close_period: Duration::from_secs(3_600),
            amount: 5_000_000,
        };
        stage(&mut queue, &consumer(), vec![open], &BTreeMap::new()).unwrap();
        assert!(queue.wants().is_empty());
        assert_eq!(queue.opens().len(), 1);
    }

    #[test]
    fn a_step_the_stage_cant_take_is_refused_with_what_it_can() {
        let mut queue = queue();
        let err = stage(
            &mut queue,
            &consumer(),
            vec![],
            &BTreeMap::from([(tag(1), Intent::Elapse)]),
        )
        .unwrap_err();
        let StageError::Refused {
            intent, stage, can, ..
        } = &err
        else {
            panic!("{err}");
        };
        assert_eq!((*intent, stage.as_str()), (Intent::Elapse, "Opened"));
        assert_eq!(
            can,
            &[Can::Add, Can::Close],
            "the adaptor's sub is not ours"
        );
        assert!(queue.wants().is_empty(), "nothing staged");
    }

    #[test]
    fn a_tag_not_ours_is_no_channel() {
        let mut queue = queue();
        let intents = BTreeMap::from([(tag(7), Intent::Close)]);
        let err = stage(&mut queue, &consumer(), vec![], &intents).unwrap_err();
        assert!(matches!(err, StageError::NoChannel(_)), "{err}");
        // Someone else's key: not ours either.
        let err = stage(
            &mut queue,
            &fixtures::vk(fixtures::ADAPTOR),
            vec![],
            &BTreeMap::from([(tag(1), Intent::Close)]),
        )
        .unwrap_err();
        assert!(matches!(err, StageError::NoChannel(_)), "{err}");
    }
}
