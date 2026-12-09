use crate::{
    Adaptor, Connector, core, l1, l2,
    wasm::{
        self, AdaptorInfo, ChannelOutput, Hash32, Invoice, Lock, NetworkId, Quote, ShelleyAddress,
        SigningKey, Stubs, Tag, Wallet,
    },
};
use anyhow::anyhow;
use konduit_rail::RESERVED_NAME;
use std::{rc::Rc, sync::Arc};
use wasm_bindgen::prelude::*;
use web_time::{Duration, SystemTime, UNIX_EPOCH};

/// A period during which we tolerate the adaptor to hold onto an extra locked cheque. This
/// effectively extends the timeout, simply to ensure that clocks skew between the consumer and
/// adaptor aren't causing any weird concurrence issue.
///
/// In principle, this can be relatively small but there's no particular risk in having it high. It
/// simply increases the delay before which we consider a payment "expired".
const LOCKED_CHEQUE_GRACE_PERIOD: Duration = Duration::from_secs(60);

/// A 'black-box' API for Konduit L1 & L2 operations.
#[wasm_bindgen]
pub struct Konduit {
    network_id: NetworkId,

    // Address at which is deployed the Konduit validator. We could also cache the UTxO
    // corresponding to the address to avoid re-fetching it on every single request.
    script_deployment_address: ShelleyAddress,

    // Rudimentary wallet holding the consumer's credentials.
    wallet: Wallet,

    // Connection to a connector, as a result since it could initially be missing.
    connector: wasm::Result<Rc<Connector>>,

    // Connection to an adaptor, as a result since it could initially be missing.
    adaptor: wasm::Result<Adaptor>,
}

impl Konduit {
    fn l1_client(&self) -> wasm::Result<l1::Client<'_>> {
        Ok(l1::Client::new(self.connector.as_ref()?))
    }

    /// The wallet paying for L1 transactions: for now, the consumer's own key.
    // `Embedded` wants an `Arc`; wasm is single-threaded, so wrapping the `Rc` is harmless.
    #[allow(clippy::arc_with_non_send_sync)]
    fn fee_wallet(&self) -> wasm::Result<cardano_wallet::Embedded<Rc<Connector>>> {
        Ok(cardano_wallet::Embedded::with_key(
            Arc::new(self.connector.clone()?),
            self.wallet.signing_key().clone(),
            self.wallet.stake_credential(),
        ))
    }

    fn l2_client(&self) -> wasm::Result<l2::Client<'_>> {
        Ok(l2::Client::new(
            self.adaptor.as_ref()?,
            self.wallet.signing_key(),
        ))
    }

    async fn squash(
        &self,
        client: l2::Client<'_>,
        _tag: &core::Tag, // FIXME : Why is this part of the signature
        squash_status: core::squash::Response,
        stubs: &mut Stubs,
    ) -> wasm::Result<SyncStatus> {
        let mut sync_status = SyncStatus {
            owed: 0,
            squashed: client
                .sync(squash_status, true, &stubs.stubs)
                .await?
                .into_iter()
                .map(From::from)
                .collect(),
        };

        sync_status.owed = if let Some(wire_receipt) = client.receipt().await? {
            let mut receipt: core::Receipt = wire_receipt.into();
            // Prune expired *locked* cheques, including a grace period.
            let now = get_current_time() - LOCKED_CHEQUE_GRACE_PERIOD;
            receipt.apply_timeout(core::Duration::from_secs(now.as_secs()));

            // We have *just squashed* everything with the adaptor, hence we do not expect any
            // unlocked cheques to be present in the receipt. If it's the case, then the
            // adaptor is doing something odd and we should abort.
            if receipt.unlockeds().next().is_some() {
                return Err(anyhow!(
                    "found unlocked cheques even after squashing; adaptor is onto something..."
                )
                .into());
            }

            receipt.owed()
        } else {
            0
        };

        tracing::debug!(
            owed = sync_status.owed,
            squashed = sync_status.squashed.len(),
            "l2.synced"
        );

        Ok(sync_status)
    }
}

/// A 'black-box' API for Konduit L1 & L2 operations.
#[wasm_bindgen]
impl Konduit {
    /// Restore an instance from a signing key. Everything else (connector, adaptor, ...) is
    /// initially NOT configured.
    ///
    /// Note that this take ownership of the signing key /!\, to prevent it from leaking elsewhere
    /// afterwards.
    #[wasm_bindgen(constructor)]
    pub fn new(
        network_id: &NetworkId,
        script_deployment_address: &ShelleyAddress,
        signing_key: SigningKey,
    ) -> Self {
        Konduit {
            network_id: *network_id,
            script_deployment_address: script_deployment_address.clone(),
            wallet: Wallet::new((*network_id).into(), signing_key.into()),
            connector: Err(anyhow!("no available connector").into()),
            adaptor: Err(anyhow!("no available adaptor").into()),
        }
    }

    /// A handle on the underlying wallet.
    #[wasm_bindgen(getter, js_name = "wallet")]
    pub fn wallet(&self) -> Wallet {
        self.wallet.clone()
    }

    /// Current network id for which the app is configured.
    #[wasm_bindgen(getter, js_name = "networkId")]
    pub fn network_id(&self) -> NetworkId {
        self.network_id
    }
}

// Connector-related interface
#[wasm_bindgen]
impl Konduit {
    /// Get a reference to the connector.
    #[wasm_bindgen(getter, js_name = "connector")]
    pub fn connector(&self) -> wasm::Result<wasm::Connector> {
        self.connector.clone().map(Into::into)
    }

    /// Configure or reconfigure the associated connector for the instance.
    #[wasm_bindgen(setter, js_name = "connector")]
    pub fn set_connector(&mut self, connector: wasm::Connector) {
        self.connector = Ok(connector.into());
    }
}

// Adaptor-related interface
#[wasm_bindgen]
impl Konduit {
    /// Configure an (unauthenticated) adaptor, without a defined tag yet. Suitable to get the
    /// adaptor info and other non-authenticated operations.
    #[wasm_bindgen(getter, js_name = "adaptorInfo")]
    pub fn adaptor_info(&self) -> wasm::Result<AdaptorInfo> {
        let ir = core::info::Response::<()>::from(self.adaptor.as_ref()?.info().clone());
        Ok(ir.into())
    }

    /// Configure an (unauthenticated) adaptor, without a defined tag yet. Suitable to get the
    /// adaptor info and other non-authenticated operations.
    #[wasm_bindgen(setter, js_name = "adaptor")]
    pub fn set_adaptor(&mut self, adaptor: wasm::Adaptor) {
        self.adaptor = Ok(adaptor.into());
    }

    /// Recover a previously known tag, if any.
    #[wasm_bindgen(js_name = "setChannelTag")]
    pub fn set_channel_tag(&mut self, tag: &Tag) -> wasm::Result<()> {
        if self.adaptor.as_ref()?.tag() != Some(tag) {
            let tag: core::Tag = tag.clone().into();
            let verification_key = core::to_verifying_key(self.wallet.verification_key());
            let keytag = core::Keytag::new(&verification_key, &tag);
            self.adaptor.as_mut()?.set_keytag(Some(&keytag));
        }

        Ok(())
    }

    /// Remove any existing channel tag
    #[wasm_bindgen(js_name = "resetChannelTag")]
    pub fn reset_channel_tag(&mut self) -> wasm::Result<()> {
        self.adaptor.as_mut()?.set_keytag(None);
        Ok(())
    }

    /// Get a quote for an invoice returned by the merchant.
    ///
    /// Terminal only: this pays the adaptor itself, under konduit's own
    /// reserved name and with no instruction. Paying onward through a
    /// rail means naming one, which this api does not yet do.
    #[wasm_bindgen(js_name = "getQuoteFor")]
    pub async fn get_quote_for(&self, invoice: &Invoice) -> wasm::Result<Quote> {
        Ok(self
            .l2_client()?
            .quote(RESERVED_NAME, invoice.amount, Vec::new())
            .await?
            .into())
    }
}

// Channel(s) related interfaces
#[wasm_bindgen]
impl Konduit {
    /// Find channels that belongs to "us"
    #[wasm_bindgen(js_name = "channels")]
    pub async fn channels(&self) -> wasm::Result<Vec<ChannelOutput>> {
        let stake_credential: Option<core::Credential> = self.wallet.stake_credential();
        let own = core::to_verifying_key(self.wallet.verification_key());
        Ok(self
            .l1_client()?
            .channels(|vk| *vk == own, stake_credential.as_ref())
            .await?
            .map(|(_, channel)| ChannelOutput::from(channel))
            .collect())
    }

    /// Open a channel with the given tag and initial deposit.
    #[wasm_bindgen(js_name = "openChannel")]
    pub async fn open_channel(&self, tag: &Tag, amount: u64) -> wasm::Result<Hash32> {
        let tag: core::Tag = tag.clone().into();

        tracing::debug!(%tag, "l1.open");

        let adaptor = self.adaptor.as_ref()?;
        let adaptor_key = adaptor.info().channel_parameters.adaptor_key;
        let close_period = adaptor.info().channel_parameters.close_period;

        let opens = vec![core::consumer::OpenIntent {
            tag: tag.clone(),
            sub_vkey: adaptor_key,
            close_period,
            amount,
        }];

        let open_tx: Hash32 = self
            .l1_client()?
            .execute(
                self.wallet.signing_key(),
                &self.fee_wallet()?,
                self.wallet.stake_credential().as_ref(),
                opens,
                Default::default(),
                &self.script_deployment_address,
            )
            .await?
            .txid
            .into();

        Ok(open_tx)
    }

    /// Add funds to an existing channel.
    #[wasm_bindgen(js_name = "addToChannel")]
    pub async fn add_to_channel(&self, amount: u64) -> wasm::Result<Hash32> {
        let tag: core::Tag = self
            .adaptor
            .as_ref()?
            .tag()
            .ok_or::<wasm::Error>(
                anyhow!("add_to_channel: no tag set: attempting to add to non-existing channel?")
                    .into(),
            )?
            .clone();

        let add_tx: Hash32 = self
            .l1_client()?
            .execute(
                self.wallet.signing_key(),
                &self.fee_wallet()?,
                self.wallet.stake_credential().as_ref(),
                vec![],
                From::from([(tag, core::consumer::Intent::Add(amount))]),
                &self.script_deployment_address.clone(),
            )
            .await?
            .txid
            .into();

        Ok(add_tx)
    }

    /// Synchronize the channel with the adaptor.
    #[wasm_bindgen(js_name = "syncChannel")]
    pub async fn sync_channel(&self, stubs: &mut Stubs) -> wasm::Result<SyncStatus> {
        if let Some(tag) = self.adaptor.as_ref()?.tag() {
            tracing::debug!(%tag, "l2.sync");
            let client = self.l2_client()?;
            let squash_status = client.squash(core::SquashBody::default()).await?;
            self.squash(client, tag, squash_status, stubs).await
        } else {
            tracing::debug!("l2.sync_no_tag");
            Ok(SyncStatus::default())
        }
    }

    /// Pay a CLN invoice using a previously established quote.
    #[wasm_bindgen(js_name = "pay")]
    pub async fn pay(
        &self,
        invoice: &Invoice,
        quote: &Quote,
        stubs: &mut Stubs,
    ) -> wasm::Result<SyncStatus> {
        if let Some(tag) = self.adaptor.as_ref()?.tag() {
            tracing::debug!(%tag, "l2.pay");
            let client = self.l2_client()?;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(anyhow::Error::from)?;
            if invoice.timeout.as_millis() <= now.as_millis() {
                return Err(anyhow!("CLN invoice has expired").into());
            }
            let outcome = client
                .commit(
                    &mut stubs.stubs,
                    &mut stubs.save,
                    RESERVED_NAME,
                    invoice.lock,
                    quote,
                    Vec::new(),
                )
                .await?;
            let _ = &outcome;
            tracing::debug!("l2.paid");
            // Resolved or pending, the inbound leg is settled by squash.
            let squash_status = client.squash_status().await?;
            self.squash(client, tag, squash_status, stubs).await
        } else {
            Err(anyhow!("pay: no tag set; is the channel open?").into())
        }
    }

    /// Close the currently active channel, if any.
    #[wasm_bindgen(js_name = "closeChannel")]
    pub async fn close_channel(&self) -> wasm::Result<Hash32> {
        let tag: core::Tag = self
            .adaptor
            .as_ref()?
            .tag()
            .ok_or::<wasm::Error>(
                anyhow!("close_channel: no tag set: attempting to close non-existing channel?")
                    .into(),
            )?
            .clone();

        let close_tx: Hash32 = self
            .l1_client()?
            .execute(
                self.wallet.signing_key(),
                &self.fee_wallet()?,
                self.wallet.stake_credential().as_ref(),
                vec![],
                From::from([(tag, core::consumer::Intent::Close)]),
                &self.script_deployment_address.clone(),
            )
            .await?
            .txid
            .into();

        Ok(close_tx)
    }
}

fn get_current_time() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_else(|e| unreachable!("couldn't compute duration since UNIX epoch: {e} !?"))
}

#[wasm_bindgen]
#[derive(Debug, Clone, Default)]
#[doc = "A summary of a syncChannel operation."]
pub struct SyncStatus {
    pub owed: u64,
    // Unlocked cheques that have just been squashed.
    squashed: Vec<Lock>,
}

#[wasm_bindgen]
impl SyncStatus {
    #[wasm_bindgen(getter, js_name = "squashed")]
    pub fn _wasm_squashed(&self) -> Vec<Lock> {
        self.squashed.clone()
    }
}
