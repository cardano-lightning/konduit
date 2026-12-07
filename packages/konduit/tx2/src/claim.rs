//! What an adaptor claims from its channels: which wants are worth a tx. Pure: the caller
//! stages what [`claims`] returns on a [`crate::queue::Queue`].
//!
//! Per channel whose adaptor key is ours and whose receipt we hold, the claim the stage allows
//! ([`Want::from_claim`]): `Sub` while opened, `Respond` once closed, `Unlock` once responded.
//!
//! A `Respond` always goes in, however small: the consumer can elapse the channel (taking
//! everything) once the close period is up, so it's the adaptor's only window. Anything else
//! must gain at least [`Policy::min_single`], and the lot at least [`Policy::min_total`], or
//! the fee isn't worth it.

use std::collections::BTreeMap;

use cardano_sdk::Input;
use konduit_core::{Keytag, Receipt, Stage, VerifyingKey};

use crate::{Channel, Interval, step::Want};

#[derive(Debug, Clone)]
pub struct Policy {
    /// Least gain for a channel to be claimed (a `Respond` is always claimed).
    pub min_single: u64,
    /// Least gain for the tx, unless it carries a `Respond`.
    pub min_total: u64,
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("insufficient total gain: policy min_total = {min_total}, gain = {gain}")]
pub struct InsufficientTotalGain {
    pub min_total: u64,
    pub gain: u64,
}

/// The claims worth making under `interval`, by channel utxo. Channels whose adaptor key
/// isn't `adaptor`, or with no receipt, or with nothing to claim, are left out.
pub fn claims(
    channels: &BTreeMap<Input, Channel>,
    adaptor: &VerifyingKey,
    receipts: &BTreeMap<Keytag, Receipt>,
    interval: &Interval,
    policy: &Policy,
) -> Result<Vec<(Input, Want)>, InsufficientTotalGain> {
    let mut total = 0u64;
    let mut has_respond = false;
    let mut claims = Vec::new();
    for (input, channel) in channels {
        if &channel.constants().sub_vkey != adaptor {
            continue;
        }
        let Some(receipt) = receipts.get(&channel.keytag()) else {
            continue;
        };
        let want = Want::from_claim(
            channel.stage(),
            receipt.squash().clone().into_unverified(),
            receipt
                .cheques()
                .cloned()
                .map(|c| c.into_unverified())
                .collect(),
        );
        let Ok(will) = channel.resolve(want.clone(), interval) else {
            continue;
        };
        let is_respond = matches!(channel.stage(), Stage::Closed(..));
        if !is_respond && will.gain() < policy.min_single {
            continue;
        }
        has_respond |= is_respond;
        total += will.gain();
        claims.push((input.clone(), want));
    }
    if !has_respond && total < policy.min_total {
        return Err(InsufficientTotalGain {
            min_total: policy.min_total,
            gain: total,
        });
    }
    Ok(claims)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::*;
    use konduit_core::{Duration, Indexes, Squash, SquashBody, Tag};

    const NOW: u64 = 1_800_000_000;

    fn interval() -> Interval {
        Interval::around(
            Duration::from_secs(NOW),
            Duration::from_secs(60),
            Duration::from_secs(60),
        )
    }

    /// The consumer's squash for channel `tag`, owing `amount`.
    fn receipt(tag: u8, amount: u64) -> (Keytag, Receipt) {
        let tag = Tag::from(vec![tag]);
        let body = SquashBody::new(amount, 1, Indexes::default()).unwrap();
        (
            Keytag::new(&vk(CONSUMER), &tag),
            Receipt::new(Squash::make(&sk(CONSUMER), &tag, body)),
        )
    }

    fn opened(tag: u8) -> Channel {
        channel(tag, 50_000_000, Stage::Opened(0, vec![]))
    }

    /// Closed, with time left to respond.
    fn closed(tag: u8) -> Channel {
        channel(
            tag,
            50_000_000,
            Stage::Closed(0, vec![], Duration::from_secs(NOW + 3_600)),
        )
    }

    fn policy(min_single: u64, min_total: u64) -> Policy {
        Policy {
            min_single,
            min_total,
        }
    }

    #[test]
    fn claims_what_is_owed_on_our_channels_only() {
        let mut theirs = opened(3);
        theirs = Channel::new_ada(
            None,
            konduit_core::Constants {
                sub_vkey: vk(WALLET),
                ..theirs.constants().clone()
            },
            theirs.amount(),
            theirs.stage().clone(),
        );
        let channels = BTreeMap::from([
            (input(1, 0), opened(1)),
            (input(2, 0), opened(2)),
            (input(3, 0), theirs),
        ]);
        // Owed on 1 and 3; nothing known of 2.
        let receipts = BTreeMap::from([receipt(1, 1_000_000), receipt(3, 1_000_000)]);
        let claims = claims(
            &channels,
            &vk(ADAPTOR),
            &receipts,
            &interval(),
            &policy(0, 0),
        )
        .unwrap();
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].0, input(1, 0));
        assert!(matches!(claims[0].1, Want::Sub { .. }));
    }

    #[test]
    fn small_subs_wait_but_a_respond_never_does() {
        let channels = BTreeMap::from([(input(1, 0), opened(1)), (input(2, 0), closed(2))]);
        let receipts = BTreeMap::from([receipt(1, 1_000), receipt(2, 1_000)]);
        let claims = claims(
            &channels,
            &vk(ADAPTOR),
            &receipts,
            &interval(),
            &policy(1_000_000, 5_000_000),
        )
        .unwrap();
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].0, input(2, 0));
        assert!(matches!(claims[0].1, Want::Respond { .. }));
    }

    #[test]
    fn a_claimed_sub_builds_against_the_validator() {
        use crate::queue::{Queue, Settings, Utxos};

        let channel = opened(1);
        let view = Utxos::from([(input(1, 0), output(&channel))]);
        let mut settings = Settings::new(network_parameters());
        settings.change_address = Some(wallet_address());
        settings.reference_utxo = Some(reference_utxo());
        let mut queue = Queue::new(settings);
        queue.replace_view(&view);

        let receipts = BTreeMap::from([receipt(1, 3_000_000)]);
        let claims = claims(
            queue.channels(),
            &vk(ADAPTOR),
            &receipts,
            &interval(),
            &policy(0, 0),
        )
        .unwrap();
        for (input, want) in claims {
            queue.propose_input(input, want).unwrap();
        }
        queue.pick(interval()).unwrap();
        assert_eq!(queue.picked_gain(), 3_000_000);
        assert_eq!(queue.picked_signers(), vec![vk(ADAPTOR).into()]);
        queue.build(&fuel(100_000_000), &Utxos::new()).unwrap();
    }

    #[test]
    fn too_little_in_total_is_no_tx() {
        let channels = BTreeMap::from([(input(1, 0), opened(1))]);
        let receipts = BTreeMap::from([receipt(1, 2_000_000)]);
        let err = claims(
            &channels,
            &vk(ADAPTOR),
            &receipts,
            &interval(),
            &policy(1_000_000, 5_000_000),
        )
        .unwrap_err();
        assert_eq!(err.gain, 2_000_000);
    }
}
