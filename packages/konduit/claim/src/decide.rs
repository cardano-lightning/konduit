//! What an adaptor claims from its channels: which wants are worth a tx. A pure function of
//! the channels in view, what we know of each off chain, and the time.
//!
//! Per channel whose adaptor key is ours and whose receipt we hold, the claim the stage allows
//! ([`Want::from_claim`]): `Sub` while opened, `Respond` once closed, `Unlock` once responded.
//!
//! A `Respond` is mandatory, however small: the consumer can elapse the channel (taking
//! everything) once the close period is up, so it's the adaptor's only window. But not too
//! early: while the channel is still [`Claimable::live`] (it backs the server, so the receipt
//! may still grow), the respond waits until less than [`Config::panic_respond`] is left of the
//! close period. Once the server no longer serves the channel, the receipt is final and the
//! respond goes at once.
//!
//! Anything else is economic: it must gain at least [`Config::min_single`], and the economic
//! lot at least [`Config::min_total`], or the fee isn't worth it. When a respond goes anyway,
//! economic claims ride along whatever their total: the fee is paid already.

use std::collections::BTreeMap;

use cardano_sdk::Input;
use konduit_core::{Duration, Keytag, Receipt, Stage, VerifyingKey};
use konduit_tx2::{Channel, Interval, step::Want};

#[derive(Debug, Clone)]
pub struct Config {
    /// Least gain for a channel to be claimed (a `Respond` is always claimed).
    pub min_single: u64,
    /// Least economic gain for a tx, unless it carries a `Respond`.
    pub min_total: u64,
    /// How long before the close period is up a `Respond` on a live channel goes anyway.
    pub panic_respond: Duration,
}

/// What we know of a channel off chain.
#[derive(Debug, Clone)]
pub struct Claimable {
    pub receipt: Receipt,
    /// The channel still backs the server: the receipt may still grow.
    pub live: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("insufficient total gain: min_total = {min_total}, gain = {gain}")]
pub struct InsufficientTotalGain {
    pub min_total: u64,
    pub gain: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Decision {
    /// The claims worth making now, by channel utxo.
    pub claims: Vec<(Input, Want)>,
    /// Economic claims held back as too little in total.
    pub held: Option<InsufficientTotalGain>,
    /// Responds waiting for the channel to settle down, or the panic window.
    pub waiting: Vec<Input>,
}

/// The claims worth making under `interval` at `now`. Channels whose adaptor key isn't
/// `adaptor`, or that we know nothing of, or with nothing to claim, are left out.
pub fn decide(
    channels: &BTreeMap<Input, Channel>,
    adaptor: &VerifyingKey,
    claimables: &BTreeMap<Keytag, Claimable>,
    interval: &Interval,
    now: Duration,
    config: &Config,
) -> Decision {
    let mut mandatory = Vec::new();
    let mut economic = Vec::new();
    let mut waiting = Vec::new();
    let mut total = 0u64;
    for (input, channel) in channels {
        if &channel.constants().sub_vkey != adaptor {
            continue;
        }
        let Some(claimable) = claimables.get(&channel.keytag()) else {
            continue;
        };
        let receipt = &claimable.receipt;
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
        if let Stage::Closed(_, _, elapse_at) = channel.stage() {
            if claimable.live && elapse_at.saturating_sub(now) > config.panic_respond {
                waiting.push(input.clone());
            } else {
                mandatory.push((input.clone(), want));
            }
            continue;
        }
        if will.gain() < config.min_single {
            continue;
        }
        total += will.gain();
        economic.push((input.clone(), want));
    }
    let held = (mandatory.is_empty() && total < config.min_total && total > 0).then_some(
        InsufficientTotalGain {
            min_total: config.min_total,
            gain: total,
        },
    );
    let claims = if mandatory.is_empty() && total < config.min_total {
        mandatory
    } else {
        mandatory.into_iter().chain(economic).collect()
    };
    Decision {
        claims,
        held,
        waiting,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use konduit_core::{Indexes, Squash, SquashBody, Tag};
    use konduit_tx2::fixtures::*;

    const NOW: u64 = 1_800_000_000;

    fn now() -> Duration {
        Duration::from_secs(NOW)
    }

    fn interval() -> Interval {
        Interval::around(now(), Duration::from_secs(60), Duration::from_secs(60))
    }

    /// The consumer's squash for channel `tag`, owing `amount`.
    fn claimable(tag: u8, amount: u64, live: bool) -> (Keytag, Claimable) {
        let tag = Tag::from(vec![tag]);
        let body = SquashBody::new(amount, 1, Indexes::default()).unwrap();
        (
            Keytag::new(&vk(CONSUMER), &tag),
            Claimable {
                receipt: Receipt::new(Squash::make(&sk(CONSUMER), &tag, body)),
                live,
            },
        )
    }

    fn opened(tag: u8) -> Channel {
        channel(tag, 50_000_000, Stage::Opened(0, vec![]))
    }

    /// Closed, with `left` seconds left to respond.
    fn closed(tag: u8, left: u64) -> Channel {
        channel(
            tag,
            50_000_000,
            Stage::Closed(0, vec![], Duration::from_secs(NOW + left)),
        )
    }

    fn config(min_single: u64, min_total: u64) -> Config {
        Config {
            min_single,
            min_total,
            panic_respond: Duration::from_secs(600),
        }
    }

    fn decide_(
        channels: &BTreeMap<Input, Channel>,
        claimables: &BTreeMap<Keytag, Claimable>,
        config: &Config,
    ) -> Decision {
        decide(
            channels,
            &vk(ADAPTOR),
            claimables,
            &interval(),
            now(),
            config,
        )
    }

    #[test]
    fn claims_what_is_owed_on_our_channels_only() {
        let theirs = opened(3);
        let theirs = Channel::new_ada(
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
        let claimables =
            BTreeMap::from([claimable(1, 1_000_000, true), claimable(3, 1_000_000, true)]);
        let decision = decide_(&channels, &claimables, &config(0, 0));
        assert_eq!(decision.claims.len(), 1);
        assert_eq!(decision.claims[0].0, input(1, 0));
        assert!(matches!(decision.claims[0].1, Want::Sub { .. }));
    }

    #[test]
    fn a_respond_on_a_settled_channel_goes_whatever_its_size_and_subs_ride_along() {
        let channels = BTreeMap::from([(input(1, 0), opened(1)), (input(2, 0), closed(2, 3_600))]);
        let claimables =
            BTreeMap::from([claimable(1, 2_000_000, true), claimable(2, 1_000, false)]);
        let decision = decide_(&channels, &claimables, &config(1_000_000, 5_000_000));
        assert_eq!(decision.claims.len(), 2);
        assert!(matches!(decision.claims[0].1, Want::Respond { .. }));
        assert_eq!(decision.claims[0].0, input(2, 0));
        assert!(matches!(decision.claims[1].1, Want::Sub { .. }));
        assert_eq!(decision.held, None);
    }

    #[test]
    fn a_respond_on_a_live_channel_waits_for_the_panic_window() {
        let channels = BTreeMap::from([(input(2, 0), closed(2, 3_600))]);
        let claimables = BTreeMap::from([claimable(2, 1_000, true)]);
        let decision = decide_(&channels, &claimables, &config(0, 0));
        assert!(decision.claims.is_empty());
        assert_eq!(decision.waiting, vec![input(2, 0)]);

        let channels = BTreeMap::from([(input(2, 0), closed(2, 300))]);
        let decision = decide_(&channels, &claimables, &config(0, 0));
        assert_eq!(decision.claims.len(), 1);
        assert!(matches!(decision.claims[0].1, Want::Respond { .. }));
        assert!(decision.waiting.is_empty());
    }

    #[test]
    fn small_subs_wait() {
        let channels = BTreeMap::from([(input(1, 0), opened(1)), (input(2, 0), opened(2))]);
        let claimables = BTreeMap::from([claimable(1, 1_000, true), claimable(2, 2_000_000, true)]);
        let decision = decide_(&channels, &claimables, &config(1_000_000, 5_000_000));
        assert!(decision.claims.is_empty());
        // The small one doesn't count toward the total.
        assert_eq!(
            decision.held,
            Some(InsufficientTotalGain {
                min_total: 5_000_000,
                gain: 2_000_000
            })
        );
    }

    #[test]
    fn nothing_owed_is_nothing_held() {
        let channels = BTreeMap::from([(input(1, 0), opened(1))]);
        let decision = decide_(&channels, &BTreeMap::new(), &config(0, 1));
        assert!(decision.claims.is_empty());
        assert_eq!(decision.held, None);
    }
}
