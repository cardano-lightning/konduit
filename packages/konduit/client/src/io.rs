//! How a consumer reaches the world: the chain, the wallet, adaptors over http, and where the
//! stubs' changes are saved. Part of a [`crate::Ctx`].
//!
//! The chain and the wallet are optional: what needs neither (paying on a cached channel,
//! asking an adaptor, the queue's own edits) runs without them, and what needs them says so.
//!
//! The steps [`crate::Ctx`]'s operations share are here, on the parts: each reaches out, then
//! records what it learned in the [`State`].

use crate::{
    Adaptor,
    cache::Info,
    config::{Config, NoAdaptor},
    l1, l2,
    state::State,
    stubs::Save,
};
use anyhow::{Result, anyhow};
use cardano_connector::CardanoConnector;
use cardano_wallet::Wallet;
use http_client::{Transport, codec};
use konduit_core::Keytag;
use konduit_l2_dto::{info, squash};
use konduit_tx2::Queue;

/// How to reach an adaptor, given its url.
pub type Http<T> = Box<dyn Fn(&str) -> http_client::Client<T, codec::Json>>;

pub struct Io<C, W, T: Transport> {
    pub chain: Option<C>,
    /// Who pays for transactions: fuel, collateral, change, submission. Not the keyring: the
    /// key that owns a channel need not be the one that pays for stepping it.
    pub wallet: Option<W>,
    pub http: Http<T>,
    /// Where each change to the stubs is saved, before it's applied.
    pub save: Save,
}

impl<C, W, T> Io<C, W, T>
where
    C: CardanoConnector,
    W: Wallet,
    T: Transport,
    T::Error: Into<anyhow::Error>,
{
    /// No chain, no wallet.
    pub fn new(
        http: impl Fn(&str) -> http_client::Client<T, codec::Json> + 'static,
        save: Save,
    ) -> Self {
        Self {
            chain: None,
            wallet: None,
            http: Box::new(http),
            save,
        }
    }

    pub fn l1(&self, tuning: &l1::Tuning) -> Result<l1::Client<'_, C>> {
        let chain = self
            .chain
            .as_ref()
            .ok_or_else(|| anyhow!("no chain backend"))?;
        Ok(l1::Client::with_tuning(chain, tuning.clone()))
    }

    pub fn wallet(&self) -> Result<&W> {
        self.wallet.as_ref().ok_or_else(|| anyhow!("no wallet"))
    }

    /// Asks the named adaptor who it is and on what terms, and caches the answer.
    pub async fn sync_info(
        &self,
        config: &Config,
        state: &mut State,
        name: &str,
    ) -> Result<info::Response> {
        let url = config.url(name)?;
        let info = Adaptor::new((self.http)(&url), None).await?.info().clone();
        state.cache.insert_info(
            &url,
            Info {
                fetched_at: l2::now(),
                response: info.clone(),
            },
        );
        Ok(info)
    }

    /// Asks every named adaptor not heard from yet who it is; returns those that didn't answer.
    pub async fn sync_unheard(&self, config: &Config, state: &mut State) -> Vec<String> {
        let mut unreachable = Vec::new();
        for (name, url) in &config.adaptors {
            if state.cache.info(url).is_none() && self.sync_info(config, state, name).await.is_err()
            {
                unreachable.push(name.clone());
            }
        }
        unreachable
    }

    /// The L1 queue over the chain as it is now: what was saved, restored, and what has landed
    /// settled. The validator is looked for at the host address, or `url`'s if none is set.
    pub async fn queue(
        &self,
        config: &Config,
        state: &mut State,
        url: Option<&str>,
    ) -> Result<Queue> {
        let host_address = config.host_address(&state.cache, url)?;
        let mut queue = self
            .l1(&config.l1_tuning)?
            .queue(self.wallet()?, None, &host_address)
            .await?;
        let keyring = &config.keyring;
        queue.keep_if(|channel| {
            let constants = channel.constants();
            keyring.has(&constants.add_vkey) || keyring.has(&constants.sub_vkey)
        });
        queue.restore(state.queue.clone());
        queue.settle();
        state.queue = queue.save();
        Ok(queue)
    }

    /// The name of the adaptor serving `keytag`. If what's cached doesn't tell one adaptor,
    /// the named adaptors not heard from yet are asked first.
    pub async fn serving(
        &self,
        config: &Config,
        state: &mut State,
        keytag: &Keytag,
    ) -> Result<String> {
        Ok(match config.adaptor_of(&state.cache, keytag) {
            Err(NoAdaptor::Missing { .. }) => {
                let unreachable = self.sync_unheard(config, state).await;
                config
                    .adaptor_of(&state.cache, keytag)
                    .map_err(|e| match e {
                        NoAdaptor::Missing { keytag, key, .. } => NoAdaptor::Missing {
                            keytag,
                            key,
                            unreachable,
                        },
                        e => e,
                    })?
            }
            other => other?,
        })
    }

    /// The adaptor serving `keytag`, from its cached `/info` (nothing asked), speaking as that
    /// channel.
    pub async fn adaptor_for(
        &self,
        config: &Config,
        state: &mut State,
        keytag: &Keytag,
    ) -> Result<Adaptor<T>> {
        let url = config.url(&self.serving(config, state, keytag).await?)?;
        let info = state
            .cache
            .info(&url)
            .ok_or_else(|| anyhow!("adaptor {url}: no info cached"))?;
        let info = info.response.clone();
        Ok(Adaptor::with_info((self.http)(&url), info, Some(keytag)))
    }

    /// Where the inbound leg stands; what it shows held is recorded in the snapshot.
    pub async fn squash_status(
        &self,
        config: &Config,
        state: &mut State,
        keytag: &Keytag,
    ) -> Result<squash::Response> {
        let adaptor = self.adaptor_for(config, state, keytag).await?;
        let signer = config.keyring.signer(&keytag.split().0)?;
        let status = l2::Client::new(&adaptor, &signer).squash_status().await?;
        if let Some(standing) = l2::Standing::from_status(&status) {
            state.record_l2(keytag, &standing);
        }
        Ok(status)
    }
}
