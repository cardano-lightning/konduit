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
use cln_rail::ctx::Opened;
use itertools::{EitherOrBoth::*, Itertools};
use konduit_core::{Keytag, VerifyingKey};
use konduit_l2_dto::AdaptorChannelParameters;
use konduit_tx2::{Channel as L1Channel, KONDUIT_VALIDATOR};

#[derive(Clone)]
pub struct Index<Connector: CardanoConnector + Send + Sync + 'static> {
    cardano: Arc<Connector>,
    db: Arc<db::Db>,
    channel_parameters: AdaptorChannelParameters,
    /// The cln rail, whose outbound channels each sync hands it (`Ctx::follow`).
    outbound: Option<Arc<cln_rail::Ctx>>,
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
            outbound: None,
            focuses: Default::default(),
        }
    }

    /// Each sync also hands `cln` its outbound channels, as the chain shows them.
    pub fn with_outbound(mut self, cln: Arc<cln_rail::Ctx>) -> Self {
        self.outbound = Some(cln);
        self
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
    async fn snapshot(&self) -> Result<BTreeMap<Input, Output>, crate::Error> {
        let credential = Credential::from_script(KONDUIT_VALIDATOR.hash);
        self.cardano
            .utxos_at(&credential, None)
            .await
            .map_err(crate::Error::chain)
    }

    /// One sync: every channel's backing from the validator's utxos. Gaining or losing a
    /// backing is info (it changes what the server accepts); the tick itself is debug.
    #[tracing::instrument(name = "index.sync", level = "debug", skip_all)]
    pub async fn sync(&self) -> Result<(), crate::Error> {
        let snapshot = self.snapshot().await?;
        if let Some(cln) = &self.outbound {
            let opened = outbound(&snapshot, &cln.verifying_key());
            for (peer, result) in cln.follow(&opened).await {
                if let Err(error) = result {
                    tracing::warn!(%peer, %error, "cln.sync_failed");
                }
            }
        }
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

/// The cln rail's outbound channels in `utxos`: by peer (the adaptor key), the opened channel
/// whose consumer key is `me`, the richest if there are several.
fn outbound(utxos: &BTreeMap<Input, Output>, me: &VerifyingKey) -> BTreeMap<VerifyingKey, Opened> {
    let mut opened: BTreeMap<VerifyingKey, Opened> = BTreeMap::new();
    for output in utxos.values() {
        let Ok(channel) = L1Channel::try_from(output) else {
            continue;
        };
        let c = channel.constants();
        if &c.add_vkey != me || !channel.stage().is_opened() {
            continue;
        }
        let amount = channel.amount();
        if opened.get(&c.sub_vkey).is_none_or(|o| o.amount < amount) {
            opened.insert(
                c.sub_vkey,
                Opened {
                    tag: c.tag.clone(),
                    amount,
                },
            );
        }
    }
    opened
}

#[cfg(test)]
mod tests {
    use super::*;
    use konduit_core::{Duration, Stage};
    use konduit_tx2::fixtures;

    #[test]
    fn the_outbound_channel_is_ours_opened_and_the_richest() {
        let ours = |tag: u8, amount: u64, stage: Stage| {
            let channel = fixtures::channel(tag, amount, stage);
            (fixtures::input(tag, 0), fixtures::output(&channel))
        };
        let utxos = BTreeMap::from([
            ours(1, 5_000_000, Stage::Opened(0, vec![])),
            ours(2, 9_000_000, Stage::Opened(0, vec![])),
            // Richer, but closed: not one to pay over.
            ours(
                3,
                20_000_000,
                Stage::Closed(0, vec![], Duration::from_secs(1)),
            ),
        ]);
        let me = fixtures::vk(fixtures::CONSUMER);
        let opened = outbound(&utxos, &me);
        assert_eq!(
            opened,
            BTreeMap::from([(
                fixtures::vk(fixtures::ADAPTOR),
                Opened {
                    tag: fixtures::constants(2).tag,
                    amount: 9_000_000
                }
            )])
        );
        // Someone else's key: none of these are its channels.
        assert!(outbound(&utxos, &fixtures::vk(fixtures::WALLET)).is_empty());
    }
}
