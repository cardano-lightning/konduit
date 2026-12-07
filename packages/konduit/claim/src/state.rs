//! The claimer's long-lived state, sans-io: a [`Queue`] kept across ticks, and the claim txs
//! sent but not yet seen to land or die. The caller reads the chain, the wallet and the clock,
//! hands them to [`State::tick`], and signs and sends the tx it returns.
//!
//! A tick:
//!
//! - **Reconcile.** A sent tx whose inputs are all gone from the view has landed: its batch is
//!   finalized. One whose validity window is past (plus a grace for the view to catch up) with
//!   an input still in view never will: its batch is rolled back.
//! - **Decide.** The view replaces the queue's; [`decide`] runs over the channels no sent tx
//!   spends. What it returns replaces what was staged: the decision is fresh every tick, so a
//!   claim it no longer wants (say, the total fell under the threshold) doesn't linger.
//! - **Build.** Picks under a short validity window, skipping channels and fuel a sent tx
//!   spends, and builds. The tx is tracked as sent; if sending fails, [`State::rejected`]
//!   rolls it back.

use std::collections::{BTreeMap, BTreeSet};

use cardano_sdk::{Hash, Input, Transaction, transaction::state::ReadyForSigning};
use konduit_core::{Duration, Keytag, VerifyingKey};
use konduit_tx2::{
    Interval, Queue,
    queue::{self, BuildError, Settings, Utxos},
};

use crate::decide::{self, Claimable, Decision, decide};

#[derive(Debug, Clone)]
pub struct Config {
    pub decide: decide::Config,
    /// How far ahead a claim tx stays valid. Short, to stay inside the node's ledger horizon.
    pub window: Duration,
    /// How long past its window a sent tx may still show in the view before it's taken as dead.
    pub grace: Duration,
}

impl Config {
    pub const DEFAULT_WINDOW: Duration = Duration(std::time::Duration::from_secs(30));
    pub const DEFAULT_GRACE: Duration = Duration(std::time::Duration::from_secs(60));
}

/// A sent claim tx.
#[derive(Debug, Clone)]
struct Sent {
    inputs: BTreeSet<Input>,
    /// End of its validity window.
    expires: Duration,
}

/// What a tick did.
#[derive(Debug, Default)]
pub struct Tick {
    /// Sent txs seen to land.
    pub landed: Vec<Hash<32>>,
    /// Sent txs that never will.
    pub dropped: Vec<Hash<32>>,
    pub decision: Decision,
    /// Claims the queue refused, with why. Shouldn't happen: [`decide`] resolves each.
    pub refused: Vec<(Input, queue::Error)>,
    /// The claim tx to sign and send, if any.
    pub tx: Option<Transaction<ReadyForSigning>>,
}

#[derive(Debug, Clone)]
pub struct State {
    queue: Queue,
    adaptor: VerifyingKey,
    config: Config,
    sent: BTreeMap<Hash<32>, Sent>,
}

impl State {
    /// `settings` must carry the reference script utxo and the change address.
    pub fn new(settings: Settings, adaptor: VerifyingKey, config: Config) -> Self {
        Self {
            queue: Queue::new(settings),
            adaptor,
            config,
            sent: BTreeMap::new(),
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Txs sent and not yet seen to land or die.
    pub fn in_flight(&self) -> usize {
        self.sent.len()
    }

    /// One tick: `view` is the validator's utxos, `fuel` the wallet's.
    pub fn tick(
        &mut self,
        view: &Utxos,
        fuel: &Utxos,
        claimables: &BTreeMap<Keytag, Claimable>,
        now: Duration,
    ) -> Result<Tick, BuildError> {
        let mut tick = Tick::default();
        self.reconcile(view, fuel, now, &mut tick);

        let spent: BTreeSet<Input> = self
            .sent
            .values()
            .flat_map(|sent| sent.inputs.iter().cloned())
            .collect();
        self.queue.replace_view(view);
        self.queue.drop_all_wants();
        let channels = self
            .queue
            .channels()
            .iter()
            .filter(|(input, _)| !spent.contains(input))
            .map(|(i, c)| (i.clone(), c.clone()))
            .collect();
        let interval = Interval::upper(now.saturating_add(self.config.window));
        tick.decision = decide(
            &channels,
            &self.adaptor,
            claimables,
            &interval,
            now,
            &self.config.decide,
        );
        for (input, want) in tick.decision.claims.iter().cloned() {
            if let Err(err) = self.queue.propose_input(input.clone(), want) {
                tick.refused.push((input, err));
            }
        }
        if !self.queue.has_staged() {
            return Ok(tick);
        }

        let max_size = self.queue.settings().build_config.max_tx_size;
        let exclude = spent
            .iter()
            .filter(|input| view.contains_key(input))
            .cloned()
            .collect();
        match self.queue.pick_within(interval.clone(), max_size, exclude) {
            Ok(()) => {}
            Err(BuildError::Empty) => return Ok(tick),
            Err(err) => return Err(err),
        }
        let fuel: Utxos = fuel
            .iter()
            .filter(|(input, _)| !spent.contains(input))
            .map(|(i, o)| (i.clone(), o.clone()))
            .collect();
        let tx = match self.queue.build(&fuel, &Utxos::new()) {
            Ok(tx) => tx,
            Err(err) => {
                self.queue.unpick();
                return Err(err);
            }
        };
        self.sent.insert(
            tx.id(),
            Sent {
                inputs: tx.inputs().collect(),
                expires: interval.upper.expect("an upper bound"),
            },
        );
        tick.tx = Some(tx);
        Ok(tick)
    }

    /// Sending `id` failed: its claims go back to be decided again.
    pub fn rejected(&mut self, id: &Hash<32>) {
        self.sent.remove(id);
        self.queue.rollback(id);
    }

    fn reconcile(&mut self, view: &Utxos, fuel: &Utxos, now: Duration, tick: &mut Tick) {
        let seen = |input: &Input| view.contains_key(input) || fuel.contains_key(input);
        let ids: Vec<Hash<32>> = self.sent.keys().cloned().collect();
        for id in ids {
            let sent = &self.sent[&id];
            if !sent.inputs.iter().any(seen) {
                self.sent.remove(&id);
                self.queue.finalize(&id);
                tick.landed.push(id);
            } else if now > sent.expires.saturating_add(self.config.grace) {
                self.sent.remove(&id);
                self.queue.rollback(&id);
                tick.dropped.push(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use konduit_core::{Indexes, Receipt, Squash, SquashBody, Stage, Tag};
    use konduit_tx2::fixtures::*;

    const NOW: u64 = 1_800_000_000;

    fn now() -> Duration {
        Duration::from_secs(NOW)
    }

    fn state() -> State {
        let mut settings = Settings::new(network_parameters());
        settings.change_address = Some(wallet_address());
        settings.reference_utxo = Some(reference_utxo());
        State::new(
            settings,
            vk(ADAPTOR),
            Config {
                decide: decide::Config {
                    min_single: 0,
                    min_total: 0,
                    panic_respond: Duration::from_secs(600),
                },
                window: Config::DEFAULT_WINDOW,
                grace: Config::DEFAULT_GRACE,
            },
        )
    }

    fn claimables(tag: u8, amount: u64) -> BTreeMap<Keytag, Claimable> {
        let tag = Tag::from(vec![tag]);
        let body = SquashBody::new(amount, 1, Indexes::default()).unwrap();
        BTreeMap::from([(
            Keytag::new(&vk(CONSUMER), &tag),
            Claimable {
                receipt: Receipt::new(Squash::make(&sk(CONSUMER), &tag, body)),
                live: true,
            },
        )])
    }

    fn view() -> Utxos {
        Utxos::from([(
            input(1, 0),
            output(&channel(1, 50_000_000, Stage::Opened(0, vec![]))),
        )])
    }

    #[test]
    fn a_claimed_sub_builds_against_the_validator() {
        let mut state = state();
        let tick = state
            .tick(
                &view(),
                &fuel(100_000_000),
                &claimables(1, 3_000_000),
                now(),
            )
            .unwrap();
        assert!(tick.refused.is_empty());
        let tx = tick.tx.expect("a claim tx");
        assert!(tx.inputs().any(|i| i == input(1, 0)));
        assert_eq!(state.in_flight(), 1);
    }

    #[test]
    fn a_sent_claim_is_not_claimed_again_until_it_lands() {
        let mut state = state();
        let fuel = fuel(100_000_000);
        let claimables = claimables(1, 3_000_000);
        let id = state
            .tick(&view(), &fuel, &claimables, now())
            .unwrap()
            .tx
            .unwrap()
            .id();

        // The view hasn't caught up: same channel, same fuel. Nothing new goes.
        let tick = state.tick(&view(), &fuel, &claimables, now()).unwrap();
        assert!(tick.tx.is_none());
        assert!(tick.decision.claims.is_empty());
        assert_eq!(state.in_flight(), 1);

        // It landed: channel and fuel are gone.
        let tick = state
            .tick(&Utxos::new(), &Utxos::new(), &claimables, now())
            .unwrap();
        assert_eq!(tick.landed, vec![id]);
        assert_eq!(state.in_flight(), 0);
    }

    #[test]
    fn a_sent_claim_still_in_view_past_its_window_is_dropped_and_claimed_again() {
        let mut state = state();
        let fuel = fuel(100_000_000);
        let claimables = claimables(1, 3_000_000);
        let first = state
            .tick(&view(), &fuel, &claimables, now())
            .unwrap()
            .tx
            .unwrap()
            .id();

        let later = now()
            .saturating_add(Config::DEFAULT_WINDOW)
            .saturating_add(Config::DEFAULT_GRACE)
            .saturating_add(Duration::from_secs(1));
        let tick = state.tick(&view(), &fuel, &claimables, later).unwrap();
        assert_eq!(tick.dropped, vec![first]);
        let again = tick.tx.expect("claimed again");
        assert_ne!(again.id(), first);
        assert_eq!(state.in_flight(), 1);
    }

    #[test]
    fn a_rejected_claim_goes_again_next_tick() {
        let mut state = state();
        let fuel = fuel(100_000_000);
        let claimables = claimables(1, 3_000_000);
        let id = state
            .tick(&view(), &fuel, &claimables, now())
            .unwrap()
            .tx
            .unwrap()
            .id();
        state.rejected(&id);
        assert_eq!(state.in_flight(), 0);
        let tick = state.tick(&view(), &fuel, &claimables, now()).unwrap();
        assert!(tick.tx.is_some());
    }
}
