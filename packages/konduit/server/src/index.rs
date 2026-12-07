//! Component responsible for setting, updating the `backing` of a channel.
//! The initial version:
//! - is naive in that it follows tip.
//! - ignores `focus` that should handle mimics.

use std::{collections::BTreeMap, sync::Arc};

use crate::{
    channel::{self, Backing},
    db,
};
use cardano_connector::CardanoConnector;
use cardano_sdk::{Credential, Input, Output};
use itertools::{EitherOrBoth::*, Itertools};
use konduit_core::Keytag;
use konduit_l2_dto::AdaptorChannelParameters;
use konduit_tx2::{Channel as L1Channel, KONDUIT_VALIDATOR};

#[derive(Clone)]
pub struct Index<Connector: CardanoConnector + Send + Sync + 'static> {
    cardano: Arc<Connector>,
    db: Arc<db::Db>,
    channel_parameters: AdaptorChannelParameters,
    // FIXME :: should be used to select lineage.
    #[allow(dead_code)]
    focuses: BTreeMap<Keytag, Input>,
}

impl<Connector: CardanoConnector + Send + Sync + 'static> Index<Connector> {
    pub fn new(
        cardano: Arc<Connector>,
        db: Arc<db::Db>,
        channel_parameters: AdaptorChannelParameters,
    ) -> Self {
        Self {
            cardano,
            db,
            channel_parameters,
            focuses: Default::default(),
        }
    }

    fn backings(&self, utxos: &BTreeMap<Input, Output>) -> BTreeMap<Keytag, Vec<Backing>> {
        let close_period = self.channel_parameters.close_period;
        let tag_length = self.channel_parameters.tag_length;
        let own_vkey = self.channel_parameters.adaptor_key;

        let candidates = utxos.values().filter_map(|output| {
            let channel = &L1Channel::try_from(output).ok()?;
            let c = channel.constants();
            // Another adaptor's channel: not ours to report on.
            if c.sub_vkey != own_vkey {
                return None;
            }
            // Ours, but not on our terms. Debug: seen again every sync.
            let keytag = channel.keytag();
            if !c.add_vkey.is_sound() {
                // A consumer key no cheque can be claimed under is no backing.
                tracing::debug!(%keytag, "index.unsound_key");
                return None;
            }
            if c.close_period < close_period {
                tracing::debug!(%keytag, "index.short_close_period");
                return None;
            }
            if c.tag.len() > tag_length {
                tracing::debug!(%keytag, "index.long_tag");
                return None;
            }
            // Closed or later: dropping its backing is reported by `sync`.
            Backing::try_from(channel).ok().map(|b| (keytag, b))
        });

        candidates.fold(BTreeMap::new(), |mut acc, (k, v)| {
            acc.entry(k).or_default().push(v);
            acc
        })
    }

    /// These should be considered confirmed utxos,
    /// acceptable to be treated as backings.
    async fn snapshot(&self) -> anyhow::Result<BTreeMap<Input, Output>> {
        let credential = Credential::from_script(KONDUIT_VALIDATOR.hash);
        let utxos = self.cardano.utxos_at(&credential, None).await?;
        Ok(utxos)
    }

    /// One sync: every channel's backing from the validator's utxos. Gaining or losing a
    /// backing is info (it changes what the server accepts); the tick itself is debug.
    #[tracing::instrument(name = "index.sync", level = "debug", skip_all)]
    pub async fn sync(&self) -> Result<(), anyhow::Error> {
        let snapshot = self.snapshot().await?;
        let left = self.db.keys()?.into_iter();
        let right = self.backings(&snapshot).into_iter();
        let (mut channels, mut backings) = (0, 0);

        for item in left.merge_join_by(right, |l, r| l.cmp(&r.0)) {
            let (k, v) = match item {
                Left(k) => (k, Vec::new()),
                Right((k, v)) => (k, v),
                Both(k, (_, v)) => (k, v),
            };
            if v.len() > 1 {
                // Mimics: the richest is taken until `focuses` picks the lineage.
                tracing::debug!(keytag = %k, n = v.len(), "index.mimics_seen");
            }
            channels += 1;
            let retain = channel::upsert_retainers(v);
            self.db.upsert(&k, |channel| {
                let before = channel.backing().clone();
                let channel = retain(channel)?;
                match (&before, channel.backing()) {
                    (None, Some(b)) => {
                        tracing::info!(keytag = %k, amount = b.amount, "index.backing_gained")
                    }
                    (Some(_), None) => tracing::info!(keytag = %k, "index.backing_lost"),
                    (Some(a), Some(b)) if a != b => {
                        tracing::debug!(keytag = %k, amount = b.amount, "index.backing_changed")
                    }
                    _ => {}
                }
                if channel.backing().is_some() {
                    backings += 1;
                }
                Ok(channel)
            })?;
        }
        tracing::debug!(utxos = snapshot.len(), channels, backings, "index.synced");
        Ok(())
    }
}
