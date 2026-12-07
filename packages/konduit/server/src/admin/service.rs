use std::{collections::BTreeMap, sync::Arc};

use crate::Invoices;
use crate::{
    channel::{self},
    db,
};
use async_trait::async_trait;
use cardano_connector::CardanoConnector;
use konduit_claim::{Claimable, Claimer, claimer};
use konduit_core::{Keytag, Lock, Secret};
use konduit_rail::{Registry, commit};
use tokio::sync::Mutex;

use super::SyncApi;

#[derive(Clone)]
pub struct Service<Connector: CardanoConnector + Send + Sync + 'static> {
    /// For the secrets a redemption needs. Which rail revealed one is
    /// not this service's business.
    rails: Arc<Registry>,
    invoices: Arc<Invoices>,
    db: Arc<db::Db>,
    /// Kept across ticks: it tracks the claim txs in flight.
    claimer: Arc<Mutex<Claimer<Connector>>>,
}

impl<Connector: CardanoConnector + Send + Sync + 'static> Service<Connector> {
    pub async fn new(
        config: claimer::Config,
        rails: Arc<Registry>,
        invoices: Arc<Invoices>,
        cardano: Arc<Connector>,
        db: Arc<db::Db>,
    ) -> anyhow::Result<Self> {
        let claimer = Claimer::new(config, cardano).await?;
        Ok(Self {
            rails,
            invoices,
            db,
            claimer: Arc::new(Mutex::new(claimer)),
        })
    }

    /// Whatever secret is to be had for each lock: konduit's own, from a
    /// payment that ended here, or a rail's, from one it carried.
    async fn get_secrets(&self, locks: Vec<Lock>) -> Result<Vec<Secret>, anyhow::Error> {
        let now = crate::time::now()?;
        let mut secrets: Vec<Secret> = Vec::new();
        for lock in locks.into_iter() {
            if let Some(secret) = self.invoices.secret(&lock, now) {
                secrets.push(secret);
                continue;
            }
            for (_, rail) in self.rails.iter() {
                if let commit::Resolution::Success(secret) = rail.reveal(&lock).await {
                    secrets.push(secret);
                    break;
                }
            }
        }
        Ok(secrets)
    }

    /// TODO :: split this off
    #[tracing::instrument(name = "unlock.tick", level = "info", skip_all)]
    pub async fn unlocks(&self) -> Result<(), anyhow::Error> {
        // This is a silly implementation.
        let keytags = self.db.keys()?;
        tracing::debug!(channels = keytags.len(), "unlock.started");
        for keytag in keytags.iter() {
            // FIXME : Race condition here
            let Some(channel) = self.db.get(keytag)? else {
                return Err(anyhow::anyhow!("Channel {} vanished", keytag));
            };
            let Some(locks) = channel
                .receipt()
                .as_ref()
                .map(|r| r.lockeds().map(|x| x.lock().to_owned()).collect::<Vec<_>>())
            else {
                tracing::debug!(%keytag, "unlock.no_receipt");
                continue;
            };
            if locks.is_empty() {
                tracing::debug!(%keytag, "unlock.no_locks");
                continue;
            }
            let secrets = self.get_secrets(locks.clone()).await?;
            tracing::debug!(
                %keytag,
                locks = locks.len(),
                secrets = secrets.len(),
                "unlock.checked"
            );
            if secrets.is_empty() {
                continue;
            }
            tracing::info!(%keytag, secrets = secrets.len(), "unlock.secrets_applied");
            self.db.update(keytag, channel::apply_secrets(secrets))?;
        }
        Ok(())
    }

    /// One claim tick, over the receipts in the db. A channel that still backs the server is
    /// live: its receipt may still grow, so a respond on it waits (see `konduit_claim::decide`).
    #[tracing::instrument(name = "claim.tick", level = "info", skip_all)]
    pub async fn claim(&self) -> Result<(), anyhow::Error> {
        let keys: Vec<Keytag> = self.db.keys()?;
        let channels = keys.len();
        let claimables = keys
            .into_iter()
            .filter_map(|k| {
                let channel = self.db.get(&k).ok().flatten()?;
                let receipt = channel.receipt().as_ref()?.to_owned();
                let live = channel.backing().is_some();
                Some((k, Claimable { receipt, live }))
            })
            .collect::<BTreeMap<_, _>>();
        let report = self.claimer.lock().await.tick(&claimables).await?;
        let tick = &report.tick;
        // debug when idle: this runs every admin tick.
        if report.submitted.is_none() && tick.landed.is_empty() && tick.dropped.is_empty() {
            tracing::debug!(
                channels,
                receipts = claimables.len(),
                pending_txs = report.in_flight,
                waiting_receipts = tick.decision.waiting.len(),
                "claim.idle"
            );
        }
        if let Some(held) = &tick.decision.held {
            tracing::info!(gain = held.gain, min_total = held.min_total, "claim.held");
        }
        for id in &tick.landed {
            tracing::info!(tx = %id, "claim.tx_landed");
        }
        for id in &tick.dropped {
            tracing::warn!(tx = %id, "claim.tx_dropped");
        }
        for (input, err) in &tick.refused {
            tracing::error!(%input, error = %err, "claim.refused");
        }
        if let Some(id) = &report.submitted {
            tracing::info!(
                tx = %id,
                claims = tick.decision.claims.len(),
                pending_txs = report.in_flight,
                "claim.tx_submitted"
            );
        }
        Ok(())
    }

    // Periodic ticker: the caller logs its Result.
    pub async fn sync(&self) -> Result<(), anyhow::Error> {
        self.unlocks().await?;
        self.claim().await?;
        Ok(())
    }
}

#[async_trait(?Send)]
impl<Connector: CardanoConnector + Send + Sync + 'static> SyncApi for Service<Connector> {
    async fn sync(&self) -> Result<(), anyhow::Error> {
        Service::sync(self).await
    }
}
