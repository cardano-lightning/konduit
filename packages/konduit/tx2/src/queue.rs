//! Staged work against konduit channels, and the txs built from it. Sans-io: the caller
//! hands in the chain view, the wallet's utxos and the validity interval (so the clock), and
//! sends what [`Queue::build`] returns. Nothing here reads the clock, the chain or the network.
//!
//! The flow:
//!
//! - **View.** [`Queue::replace_view`] takes the utxos the caller sees; the channels among
//!   them are what wants are staged against.
//! - **Staged.** [`Queue::propose`] stages a [`Want`] against a channel, named by its utxo
//!   ([`Ref::ByInput`]) or by its keytag ([`Ref::ByKeytag`], whichever utxo backs it at pick
//!   time). It is checked against the channel at once, except for time bounds, which wait for
//!   the pick. [`Queue::add_open`] stages a new channel.
//! - **Picked.** [`Queue::pick`] resolves staged work under an [`Interval`], in priority order
//!   ([`priority`]), until the next item would overrun the size budget. A want the interval
//!   can't serve stays staged.
//! - **In flight.** [`Queue::build`] builds the picked batch. If the real signed size is over
//!   the limit it re-picks under a smaller budget ([`back_off`]). A built batch is held under
//!   the tx id, with the channel utxos it spends, until [`Queue::settle`] sees it land (or
//!   [`Queue::finalize`] says so) or [`Queue::rollback`] (it didn't: back to staged, where
//!   anything staged since wins). A pick never spends a utxo an in-flight batch spends.
//! - **Kept.** [`Queue::save`] and [`Queue::restore`] carry staged and in-flight work across
//!   processes; the view is the caller's to fetch afresh.

use std::collections::{BTreeMap, BTreeSet};

use minicbor::{Decode, Encode};

use cardano_sdk::{
    Address, ChangeStrategy, Hash, Input, Output, PosixMilliseconds, SlotBound, Transaction, Value,
    address::kind, cbor::ToCbor, transaction::state::ReadyForSigning,
};
use konduit_core::{Duration, Keytag, Redeemer, Step};

use crate::{
    Channel, Interval, NetworkParameters, fuel, konduit_address,
    step::{self, Want, Will, WillCont, WillEol},
};

pub type Utxos = BTreeMap<Input, Output>;

/// A vkey witness once signed: `[bytes .size 32, bytes .size 64]`.
const VKEY_WITNESS_BYTES: usize = 101;

/// A required signer: `bytes .size 28`.
const SIGNER_BYTES: usize = 30;

/// Slack for what the estimate leaves out: fuel and collateral inputs, change output, fee,
/// CBOR length rounding.
const EXTRA_MARGIN: usize = 400;

/// Per channel spent: the input, its redeemer entry and execution units.
const INPUT_BYTES: usize = 60;

/// Per channel output: address and value, around the datum.
const OUTPUT_BYTES: usize = 80;

#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    #[error("no channel in view for this reference")]
    MissingChannel,
    #[error(transparent)]
    Step(#[from] step::Error),
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum BuildError {
    #[error("nothing staged can be picked under this interval")]
    Empty,
    #[error("a batch is already picked: build or unpick it first")]
    AlreadyPicked,
    #[error("reference script required when stepping channels")]
    MissingReference,
    #[error("change address required: set it in the settings")]
    MissingChangeAddress,
    #[error(transparent)]
    Fuel(#[from] fuel::SelectError),
    /// The builder failed: balancing, script evaluation, or anything else. Carries the full
    /// error chain (as text, to keep this `Clone`), script traces included.
    #[error("cannot build tx: {0}")]
    Build(String),
    #[error("built tx ({actual}B) exceeds the size limit ({limit}B) after every back-off")]
    Oversized { actual: usize, limit: usize },
}

/// How txs are built: tuning, with defaults. Every binary that builds txs can set it from
/// config.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct BuildConfig {
    /// Protocol `maxTxSize`, in bytes. The budget for picking is less: see [`Self::budget`].
    pub max_tx_size: usize,
    /// Fuel selected beyond what the outputs need, for the fee and change. Also the minimum
    /// collateral asked of the wallet.
    pub fee_buffer: u64,
    /// Re-picks under a smaller budget after an oversize build. 0: an oversize is an error.
    pub retries: u8,
}

impl BuildConfig {
    /// What the estimate may fill: `max_tx_size`, less the wallet's witness and a margin.
    pub fn budget(&self) -> usize {
        self.max_tx_size
            .saturating_sub(VKEY_WITNESS_BYTES + EXTRA_MARGIN)
    }
}

impl Default for BuildConfig {
    fn default() -> Self {
        Self {
            // mainnet, preprod and preview.
            max_tx_size: 16_384,
            fee_buffer: 4_000_000,
            retries: 4,
        }
    }
}

/// The slow-changing part of a queue.
#[derive(Debug, Clone)]
pub struct Settings {
    pub network_parameters: NetworkParameters,
    pub build_config: BuildConfig,
    /// The utxo carrying the konduit validator, referenced by every tx that steps a channel.
    pub reference_utxo: Option<(Input, Output)>,
    pub change_address: Option<Address<kind::Any>>,
}

impl Settings {
    pub fn new(network_parameters: NetworkParameters) -> Self {
        Self {
            network_parameters,
            build_config: BuildConfig::default(),
            reference_utxo: None,
            change_address: None,
        }
    }
}

/// Which channel a want is for.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Ref {
    /// Exactly this utxo.
    #[n(0)]
    ByInput(#[n(0)] Input),
    /// Whichever utxo backs the channel at pick time.
    #[n(1)]
    ByKeytag(#[n(0)] Keytag),
}

/// Wants and opens, staged, picked or in flight together.
#[derive(Debug, Clone, Default, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Batch {
    #[n(0)]
    #[cfg_attr(feature = "serde", serde(default, with = "pairs"))]
    wants: BTreeMap<Ref, Want>,
    #[n(1)]
    #[cfg_attr(feature = "serde", serde(default))]
    opens: BTreeMap<Keytag, Channel>,
    /// The channel utxos it spends, once built.
    #[n(2)]
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "BTreeSet::is_empty")
    )]
    spent: BTreeSet<Input>,
}

impl Batch {
    pub fn is_empty(&self) -> bool {
        self.wants.is_empty() && self.opens.is_empty()
    }

    pub fn wants(&self) -> &BTreeMap<Ref, Want> {
        &self.wants
    }

    pub fn opens(&self) -> &BTreeMap<Keytag, Channel> {
        &self.opens
    }

    /// The channel utxos it spends, once built.
    pub fn spent(&self) -> &BTreeSet<Input> {
        &self.spent
    }

    /// The channels it names by keytag: stepped, and opened.
    pub fn keytags(&self) -> impl Iterator<Item = Keytag> + '_ {
        let stepped = self.wants.keys().filter_map(|r| match r {
            Ref::ByKeytag(k) => Some(k.clone()),
            Ref::ByInput(_) => None,
        });
        stepped.chain(self.opens.keys().cloned())
    }

    /// Takes out what it holds for `keytag` (a step named by keytag, an open), as a batch.
    pub fn take_channel(&mut self, keytag: &Keytag) -> Batch {
        let mut taken = Batch::default();
        let r = Ref::ByKeytag(keytag.clone());
        if let Some(want) = self.wants.remove(&r) {
            taken.wants.insert(r, want);
        }
        if let Some(open) = self.opens.remove(keytag) {
            taken.opens.insert(keytag.clone(), open);
        }
        taken
    }

    /// Puts `other` back under `self`: what `self` already holds is newer and wins.
    fn restage(&mut self, other: Batch) {
        for (r, want) in other.wants {
            self.wants.entry(r).or_insert(want);
        }
        for (keytag, open) in other.opens {
            self.opens.entry(keytag).or_insert(open);
        }
    }
}

/// What a pick took, with the interval and the wills resolved under it.
#[derive(Debug, Clone, Default)]
struct Picked {
    interval: Interval,
    exclude: BTreeSet<Input>,
    wills: BTreeMap<Input, Will>,
    batch: Batch,
}

#[derive(Debug, Clone)]
pub struct Queue {
    settings: Settings,
    utxos: Utxos,
    channels: BTreeMap<Input, Channel>,
    staged: Batch,
    picked: Picked,
    in_flight: BTreeMap<Hash<32>, Batch>,
}

impl Queue {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            utxos: Utxos::new(),
            channels: BTreeMap::new(),
            staged: Batch::default(),
            picked: Picked::default(),
            in_flight: BTreeMap::new(),
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn settings_mut(&mut self) -> &mut Settings {
        &mut self.settings
    }

    // --- View ---

    /// Replaces the chain view with the channels among `utxos` (anything else is ignored).
    /// Staged and in-flight work stay; a picked batch goes back to staged. A want whose channel
    /// is gone stays staged: `pick` skips it, [`Queue::evict_invalid`] drops it.
    pub fn replace_view(&mut self, utxos: &Utxos) {
        self.unpick();
        self.channels = utxos
            .iter()
            .filter_map(|(input, output)| {
                Channel::try_from(output)
                    .ok()
                    .map(|channel| (input.clone(), channel))
            })
            .collect();
        self.utxos = self
            .channels
            .keys()
            .map(|input| (input.clone(), utxos[input].clone()))
            .collect();
    }

    /// Keeps only the channels `pred` accepts; wants staged against the others go.
    pub fn keep_if(&mut self, pred: impl Fn(&Channel) -> bool) {
        let dropped: BTreeSet<Input> = self
            .channels
            .iter()
            .filter(|(_, channel)| !pred(channel))
            .map(|(input, _)| input.clone())
            .collect();
        let channels = &self.channels;
        self.staged
            .wants
            .retain(|r, _| resolve(r, channels).is_none_or(|(input, _)| !dropped.contains(&input)));
        for input in &dropped {
            self.channels.remove(input);
            self.utxos.remove(input);
        }
    }

    pub fn channels(&self) -> &BTreeMap<Input, Channel> {
        &self.channels
    }

    /// The utxo `r` names now, if it's in view.
    pub fn resolve(&self, r: &Ref) -> Option<Input> {
        resolve(r, &self.channels).map(|(input, _)| input)
    }

    /// `inputs` were spent by a tx that isn't ours: they leave the view now. `ByInput` wants
    /// on them go too, and are returned. `ByKeytag` wants stay staged until a view shows the
    /// channel's successor.
    pub fn forget_spent(&mut self, inputs: &BTreeSet<Input>) -> BTreeMap<Ref, Want> {
        for input in inputs {
            self.channels.remove(input);
            self.utxos.remove(input);
        }
        inputs
            .iter()
            .filter_map(|input| {
                let r = Ref::ByInput(input.clone());
                self.staged.wants.remove(&r).map(|want| (r, want))
            })
            .collect()
    }

    // --- Staged ---

    /// Stages `want` for `r`, replacing what was staged for it. Refused if no channel in view
    /// matches, or the channel can never take it; a time bound is not checked until the pick.
    pub fn propose(&mut self, r: Ref, want: Want) -> Result<(), Error> {
        let (_, channel) = resolve(&r, &self.channels).ok_or(Error::MissingChannel)?;
        check(channel, &want)?;
        self.staged.wants.insert(r, want);
        Ok(())
    }

    pub fn propose_input(&mut self, input: Input, want: Want) -> Result<(), Error> {
        self.propose(Ref::ByInput(input), want)
    }

    pub fn propose_keytag(&mut self, keytag: Keytag, want: Want) -> Result<(), Error> {
        self.propose(Ref::ByKeytag(keytag), want)
    }

    pub fn wants(&self) -> &BTreeMap<Ref, Want> {
        &self.staged.wants
    }

    pub fn drop_want(&mut self, r: &Ref) -> Option<Want> {
        self.staged.wants.remove(r)
    }

    /// Drops what's staged for the channel at `input`, whichever way it was named.
    pub fn drop_wants_on(&mut self, input: &Input) -> Vec<Want> {
        let channels = &self.channels;
        let refs: Vec<Ref> = self
            .staged
            .wants
            .keys()
            .filter(|r| resolve(r, channels).is_some_and(|(i, _)| &i == input))
            .cloned()
            .collect();
        refs.iter()
            .filter_map(|r| self.staged.wants.remove(r))
            .collect()
    }

    pub fn drop_all_wants(&mut self) {
        self.staged.wants.clear();
    }

    /// Drops staged wants that can no longer apply, including ones whose channel left the
    /// view. Returns them.
    pub fn evict_invalid(&mut self) -> BTreeMap<Ref, Want> {
        let channels = &self.channels;
        let dead: Vec<Ref> = self
            .staged
            .wants
            .iter()
            .filter(|(r, want)| {
                resolve(r, channels).is_none_or(|(_, channel)| check(channel, want).is_err())
            })
            .map(|(r, _)| r.clone())
            .collect();
        dead.into_iter()
            .filter_map(|r| self.staged.wants.remove(&r).map(|want| (r, want)))
            .collect()
    }

    /// Stages a new channel. `false` if one with the same keytag was already staged; it is
    /// replaced.
    pub fn add_open(&mut self, channel: Channel) -> bool {
        self.staged
            .opens
            .insert(channel.keytag(), channel)
            .is_none()
    }

    pub fn opens(&self) -> &BTreeMap<Keytag, Channel> {
        &self.staged.opens
    }

    pub fn drop_open(&mut self, keytag: &Keytag) -> Option<Channel> {
        self.staged.opens.remove(keytag)
    }

    pub fn drop_all_opens(&mut self) {
        self.staged.opens.clear();
    }

    pub fn has_staged(&self) -> bool {
        !self.staged.is_empty()
    }

    // --- Picked ---

    /// Picks under `interval` within the configured size budget.
    pub fn pick(&mut self, interval: Interval) -> Result<(), BuildError> {
        let max_size = self.settings.build_config.budget();
        self.pick_within(interval, max_size, BTreeSet::new())
    }

    /// Takes staged work in [`priority`] order, as long as each next item fits `max_size`
    /// (estimated). The first that doesn't fit ends the pick. Skipped, and left staged: wants
    /// on channels in `exclude` (a sent tx spends them), and wants `interval` can't serve.
    pub fn pick_within(
        &mut self,
        interval: Interval,
        max_size: usize,
        exclude: BTreeSet<Input>,
    ) -> Result<(), BuildError> {
        if !self.picked.batch.is_empty() {
            return Err(BuildError::AlreadyPicked);
        }
        // A utxo a sent tx spends can't be spent again.
        let exclude: BTreeSet<Input> = exclude
            .into_iter()
            .chain(
                self.in_flight
                    .values()
                    .flat_map(|b| b.spent.iter().cloned()),
            )
            .collect();

        enum Item {
            Will(Ref, Input, Will),
            Open(Keytag),
        }

        let mut items: Vec<(u8, u64, Item)> = self
            .staged
            .wants
            .iter()
            .filter_map(|(r, want)| {
                let (input, channel) = resolve(r, &self.channels)?;
                if exclude.contains(&input) {
                    return None;
                }
                let will = channel.resolve(want.clone(), &interval).ok()?;
                Some((
                    priority(&will),
                    will.gain(),
                    Item::Will(r.clone(), input, will),
                ))
            })
            .chain(
                self.staged
                    .opens
                    .keys()
                    .map(|keytag| (OPEN_PRIORITY, 0, Item::Open(keytag.clone()))),
            )
            .collect();
        // Most urgent first; within a kind, the larger gain.
        items.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));

        let mut size = Size::default();
        let mut wills = BTreeMap::new();
        let mut batch = Batch::default();
        for (_, _, item) in items {
            match item {
                Item::Will(r, input, will) => {
                    let signer = will.signer(self.channels[&input].constants());
                    if !size.try_add(will_bytes(&will), Some(signer), max_size) {
                        break;
                    }
                    let want = self.staged.wants.remove(&r).expect("staged");
                    batch.wants.insert(r, want);
                    wills.insert(input, will);
                }
                Item::Open(keytag) => {
                    if !size.try_add(open_bytes(&self.staged.opens[&keytag]), None, max_size) {
                        break;
                    }
                    let open = self.staged.opens.remove(&keytag).expect("staged");
                    batch.opens.insert(keytag, open);
                }
            }
        }

        if batch.is_empty() {
            return Err(BuildError::Empty);
        }
        self.picked = Picked {
            interval,
            exclude,
            wills,
            batch,
        };
        Ok(())
    }

    /// Puts a picked batch back to staged. Idempotent.
    pub fn unpick(&mut self) {
        let picked = std::mem::take(&mut self.picked);
        self.staged.restage(picked.batch);
    }

    /// The picked batch: what goes in the tx.
    pub fn picked(&self) -> &Batch {
        &self.picked.batch
    }

    pub fn picked_wills(&self) -> &BTreeMap<Input, Will> {
        &self.picked.wills
    }

    pub fn picked_opens(&self) -> &BTreeMap<Keytag, Channel> {
        &self.picked.batch.opens
    }

    /// What the picked steps take out of the channels, less what the opens put in.
    pub fn picked_gain(&self) -> i64 {
        let stepped: i64 = self
            .picked
            .wills
            .iter()
            .map(|(input, will)| {
                let before = self.channels[input].amount() as i64;
                let after = match will {
                    Will::Cont { output, .. } => output.amount() as i64,
                    Will::Eol { .. } => 0,
                };
                before - after
            })
            .sum();
        let opened: i64 = self
            .picked
            .batch
            .opens
            .values()
            .map(|c| c.amount() as i64)
            .sum();
        stepped - opened
    }

    /// The keys that must sign the picked batch, besides the wallet's.
    pub fn picked_signers(&self) -> Vec<cardano_sdk::VerificationKey> {
        let signers: BTreeSet<cardano_sdk::VerificationKey> = self
            .picked
            .wills
            .iter()
            .map(|(input, will)| will.signer(self.channels[input].constants()).into())
            .collect();
        signers.into_iter().collect()
    }

    // --- Build ---

    /// Builds the picked batch, paying from `fuel`. `collateral`, if not empty, stands against
    /// a failing script; else the fuel inputs do. On success the batch is in flight under the
    /// tx id.
    pub fn build(
        &mut self,
        fuel: &Utxos,
        collateral: &Utxos,
    ) -> Result<Transaction<ReadyForSigning>, BuildError> {
        let limit = self.settings.build_config.budget();
        self.build_within(fuel, collateral, limit)
    }

    /// As [`Queue::build`], to `limit` rather than the configured size, e.g. after a node
    /// refused the last tx as too big (see [`back_off`]).
    pub fn build_within(
        &mut self,
        fuel: &Utxos,
        collateral: &Utxos,
        limit: usize,
    ) -> Result<Transaction<ReadyForSigning>, BuildError> {
        if self.picked.batch.is_empty() {
            return Err(BuildError::Empty);
        }
        let interval = self.picked.interval.clone();
        let exclude = self.picked.exclude.clone();
        let mut budget = limit;
        let mut retries = self.settings.build_config.retries;
        loop {
            let tx = self.assemble(fuel, collateral)?;
            let actual = tx.to_cbor().len() + self.picked_signers().len() * VKEY_WITNESS_BYTES;
            if actual <= limit {
                let picked = std::mem::take(&mut self.picked);
                let mut batch = picked.batch;
                batch.spent = picked.wills.into_keys().collect();
                self.in_flight.insert(tx.id(), batch);
                return Ok(tx);
            }
            if retries == 0 || budget <= 1 {
                return Err(BuildError::Oversized { actual, limit });
            }
            retries -= 1;
            budget = back_off(budget, actual, limit);
            self.unpick();
            self.pick_within(interval.clone(), budget, exclude.clone())?;
        }
    }

    pub fn pick_and_build(
        &mut self,
        interval: Interval,
        fuel: &Utxos,
        collateral: &Utxos,
    ) -> Result<Transaction<ReadyForSigning>, BuildError> {
        self.pick(interval)?;
        self.build(fuel, collateral)
    }

    fn assemble(
        &self,
        fuel: &Utxos,
        collateral: &Utxos,
    ) -> Result<Transaction<ReadyForSigning>, BuildError> {
        let settings = &self.settings;
        let network_id = settings.network_parameters.network_id;
        let protocol_parameters = &settings.network_parameters.protocol_parameters;
        let change_address = settings
            .change_address
            .clone()
            .ok_or(BuildError::MissingChangeAddress)?;
        let reference_inputs: Vec<Input> = settings
            .reference_utxo
            .iter()
            .map(|(input, _)| input.clone())
            .collect();
        if !self.picked.wills.is_empty() && reference_inputs.is_empty() {
            return Err(BuildError::MissingReference);
        }

        // A utxo can't be both spent and referenced.
        let fuel: Utxos = fuel
            .iter()
            .filter(|(input, _)| !reference_inputs.contains(input))
            .map(|(i, o)| (i.clone(), o.clone()))
            .collect();

        let channel_output = |channel: &Channel| {
            Output::new(
                konduit_address(network_id, channel.delegation().as_ref()).into(),
                channel.buffered_value(),
            )
            .with_datum({
                let bytes = minicbor::to_vec(channel.datum()).expect("encode");
                minicbor::decode(&bytes).expect("valid cbor round-trips into PlutusData")
            })
        };
        let outputs: Vec<Output> = self
            .picked
            .wills
            .values()
            .filter_map(|will| match will {
                Will::Cont { output, .. } => Some(channel_output(output)),
                Will::Eol { .. } => None,
            })
            .chain(self.picked.batch.opens.values().map(channel_output))
            .collect();

        let spent = self
            .picked
            .wills
            .keys()
            .map(|input| self.utxos[input].value())
            .fold(Value::new(0), |mut acc, value| {
                acc.add(value);
                acc
            });
        let produced = outputs.iter().fold(Value::new(0), |mut acc, output| {
            acc.add(output.value());
            acc
        });
        // Whatever the outputs need beyond what the channels release, plus the fee buffer.
        let mut target = fuel::saturating_sub_value(&produced, &spent);
        target.with_lovelace(target.lovelace() + settings.build_config.fee_buffer);
        let fuel_inputs = fuel::select(&fuel, &target)?;

        // One redeemer carries every step, in input order; the rest defer to it.
        let steps: Vec<Step> = self.picked.wills.values().map(Will::to_step).collect();
        let to_data = |redeemer: Redeemer| {
            let bytes = minicbor::to_vec(redeemer).expect("encode");
            minicbor::decode(&bytes).expect("valid cbor round-trips into PlutusData")
        };
        let mut main = Some(Redeemer::Main(steps));
        let inputs: Vec<_> = self
            .picked
            .wills
            .keys()
            .map(|input| {
                let redeemer = main.take().unwrap_or(Redeemer::Defer);
                (input.clone(), Some(to_data(redeemer)))
            })
            .chain(fuel_inputs.iter().map(|input| (input.clone(), None)))
            .collect();

        let collaterals: Vec<Input> = if self.picked.wills.is_empty() {
            Vec::new()
        } else if collateral.is_empty() {
            fuel_inputs.clone()
        } else {
            collateral.keys().cloned().collect()
        };
        let signatories: Vec<Hash<28>> =
            self.picked_signers().iter().map(Hash::<28>::new).collect();

        let to_slot = |d: Duration| {
            let posix = PosixMilliseconds::new(u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
            u64::from(protocol_parameters.posix_to_slot(posix))
        };
        let interval = &self.picked.interval;
        let lower = interval
            .lower
            .map_or(SlotBound::None, |d| SlotBound::Inclusive(to_slot(d)));
        let upper = interval
            .upper
            .map_or(SlotBound::None, |d| SlotBound::Exclusive(to_slot(d)));

        let resolved: Utxos = self
            .picked
            .wills
            .keys()
            .map(|input| (input.clone(), self.utxos[input].clone()))
            .chain(fuel.iter().map(|(i, o)| (i.clone(), o.clone())))
            .chain(collateral.iter().map(|(i, o)| (i.clone(), o.clone())))
            .chain(settings.reference_utxo.iter().cloned())
            .collect();

        Transaction::build(protocol_parameters, &resolved, |tx| {
            tx.with_inputs(inputs.clone())
                .with_collaterals(collaterals.clone())
                .with_reference_inputs(reference_inputs.clone())
                .with_outputs(outputs.clone())
                .with_specified_signatories(signatories.clone())
                .with_validity_interval(lower, upper)
                .with_change_strategy(ChangeStrategy::as_last_output(change_address.clone()))
                .ok()
        })
        .map_err(|err| BuildError::Build(format!("{err:#}")))
    }

    // --- In flight ---

    pub fn in_flight(&self) -> impl Iterator<Item = (&Hash<32>, &Batch)> {
        self.in_flight.iter()
    }

    /// The tx landed: its batch is done.
    pub fn finalize(&mut self, id: &Hash<32>) -> Option<Batch> {
        self.in_flight.remove(id)
    }

    /// The tx won't land: its batch goes back to staged, under anything staged since.
    pub fn rollback(&mut self, id: &Hash<32>) -> bool {
        let Some(mut batch) = self.in_flight.remove(id) else {
            return false;
        };
        batch.spent.clear();
        self.staged.restage(batch);
        true
    }

    /// Finalizes every in-flight batch the view shows landed, and returns their tx ids. Landed:
    /// a channel in view sits in a utxo the tx made, or the tx spent channel utxos and none is
    /// in view any more (an elapse or end makes none; a utxo someone else spent counts too: the
    /// stage moved on either way). A batch that only opens waits for its channels: it landed
    /// once each is in view, wherever it sits now (the adaptor may have stepped it since).
    pub fn settle(&mut self) -> Vec<Hash<32>> {
        let made: BTreeSet<Hash<32>> = self.channels.keys().map(Input::transaction_id).collect();
        let shown: BTreeSet<Keytag> = self.channels.values().map(Channel::keytag).collect();
        let channels = &self.channels;
        let landed: Vec<Hash<32>> = self
            .in_flight
            .iter()
            .filter(|(id, batch)| {
                made.contains(*id)
                    || (!batch.spent.is_empty()
                        && batch.spent.iter().all(|i| !channels.contains_key(i)))
                    || (batch.spent.is_empty()
                        && !batch.opens.is_empty()
                        && batch.opens.keys().all(|k| shown.contains(k)))
            })
            .map(|(id, _)| *id)
            .collect();
        for id in &landed {
            self.in_flight.remove(id);
        }
        landed
    }

    /// Why each staged want can't go in a tx under `interval`: its channel is out of view, a
    /// sent tx spends it, or the step itself says (a time bound). A want not listed could go,
    /// room permitting.
    pub fn blocked(&self, interval: &Interval) -> Vec<(Ref, Blocked)> {
        self.staged
            .wants
            .iter()
            .filter_map(|(r, want)| {
                let Some((input, channel)) = resolve(r, &self.channels) else {
                    return Some((r.clone(), Blocked::NotInView));
                };
                if let Some((id, _)) = self
                    .in_flight
                    .iter()
                    .find(|(_, b)| b.spent.contains(&input))
                {
                    return Some((r.clone(), Blocked::InFlight(*id)));
                }
                let blocked = channel.resolve(want.clone(), interval).err()?;
                Some((r.clone(), Blocked::Step(blocked)))
            })
            .collect()
    }

    // --- Kept ---

    /// Staged (a picked batch included) and in-flight work, to carry to another process.
    pub fn save(&self) -> Saved {
        let mut staged = self.staged.clone();
        staged.restage(self.picked.batch.clone());
        Saved {
            staged,
            in_flight: self.in_flight.clone(),
        }
    }

    /// Takes up `saved` in place of what is staged and in flight. Call after
    /// [`Queue::replace_view`].
    pub fn restore(&mut self, saved: Saved) {
        self.unpick();
        self.staged = saved.staged;
        self.in_flight = saved.in_flight;
    }
}

/// Why a staged want can't be picked.
#[derive(Debug, Clone, thiserror::Error)]
pub enum Blocked {
    #[error("not on chain")]
    NotInView,
    #[error("tx {0} is in flight on it")]
    InFlight(Hash<32>),
    #[error(transparent)]
    Step(step::Error),
}

/// What [`Queue::save`] keeps.
#[derive(Debug, Clone, Default, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Saved {
    #[n(0)]
    #[cfg_attr(feature = "serde", serde(default))]
    pub staged: Batch,
    #[n(1)]
    #[cfg_attr(feature = "serde", serde(default))]
    pub in_flight: BTreeMap<Hash<32>, Batch>,
}

/// A map whose keys aren't strings, as a list of pairs (json and toml want string keys).
#[cfg(feature = "serde")]
mod pairs {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<K: Serialize, V: Serialize, S: Serializer>(
        map: &BTreeMap<K, V>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.collect_seq(map.iter())
    }

    pub fn deserialize<'de, K, V, D>(d: D) -> Result<BTreeMap<K, V>, D::Error>
    where
        K: Deserialize<'de> + Ord,
        V: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        Ok(Vec::<(K, V)>::deserialize(d)?.into_iter().collect())
    }
}

/// The size back-off, for an oversize build or a node's refusal: shrink `budget` by the
/// overrun ratio less 5%, by at least a byte, never below 1.
pub fn back_off(budget: usize, actual: usize, limit: usize) -> usize {
    let scaled = budget as u128 * limit as u128 * 95 / (actual.max(1) as u128 * 100);
    (scaled as usize).clamp(1, budget.saturating_sub(1).max(1))
}

/// Pick order, most urgent first. Steps with a deadline come first: `Respond` before the
/// close period elapses, and `Unlock` before a pending times out; each lost is the adaptor's
/// money gone. Then claims, then what clears a channel, then the consumer's own steps.
/// Opens come last: new business never outranks an existing channel.
pub fn priority(will: &Will) -> u8 {
    match will {
        Will::Cont { step, .. } => match step {
            WillCont::Respond { .. } => 0,
            WillCont::Unlock { .. } => 1,
            WillCont::Sub { .. } => 2,
            WillCont::Expire { .. } => 4,
            WillCont::Close => 6,
            WillCont::Add { .. } => 7,
        },
        Will::Eol { step } => match step {
            WillEol::Elapse { .. } => 3,
            WillEol::End => 5,
        },
    }
}

const OPEN_PRIORITY: u8 = 8;

/// Whether `channel` could take `want` under some interval: a missing time bound is not a
/// refusal, it waits for the pick.
fn check(channel: &Channel, want: &Want) -> Result<(), step::Error> {
    match channel.resolve(want.clone(), &Interval::default()) {
        Ok(_) | Err(step::Error::Bound { .. }) => Ok(()),
        Err(err) => Err(err),
    }
}

fn resolve<'a>(r: &Ref, channels: &'a BTreeMap<Input, Channel>) -> Option<(Input, &'a Channel)> {
    match r {
        Ref::ByInput(input) => channels.get(input).map(|c| (input.clone(), c)),
        Ref::ByKeytag(keytag) => channels
            .iter()
            .find(|(_, c)| &c.keytag() == keytag)
            .map(|(i, c)| (i.clone(), c)),
    }
}

/// Estimated bytes a will adds: its input and redeemer share, its step (in the main
/// redeemer) and its continuing output (in the datum), both within the will's own encoding.
fn will_bytes(will: &Will) -> usize {
    let encoded = minicbor::to_vec(will).map(|v| v.len()).unwrap_or(0);
    let output = match will {
        Will::Cont { .. } => OUTPUT_BYTES,
        Will::Eol { .. } => 0,
    };
    INPUT_BYTES + encoded + output
}

fn open_bytes(channel: &Channel) -> usize {
    let datum = minicbor::to_vec(channel.datum())
        .map(|v| v.len())
        .unwrap_or(0);
    OUTPUT_BYTES + datum
}

/// A running size estimate. Each unique signer costs its required-signer entry and witness.
#[derive(Debug, Default)]
struct Size {
    bytes: usize,
    signers: BTreeSet<konduit_core::VerifyingKey>,
}

impl Size {
    fn total(&self) -> usize {
        self.bytes + self.signers.len() * (SIGNER_BYTES + VKEY_WITNESS_BYTES)
    }

    /// Adds `bytes` (and `signer`) if the total stays within `max`; else leaves it as it was.
    fn try_add(
        &mut self,
        bytes: usize,
        signer: Option<konduit_core::VerifyingKey>,
        max: usize,
    ) -> bool {
        let new_signer = signer.filter(|s| !self.signers.contains(s));
        let extra = new_signer.map_or(0, |_| SIGNER_BYTES + VKEY_WITNESS_BYTES);
        if self.total() + bytes + extra > max {
            return false;
        }
        self.bytes += bytes;
        if let Some(s) = new_signer {
            self.signers.insert(s);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::*;
    use konduit_core::Stage;

    const NOW: u64 = 1_800_000_000;

    fn interval() -> Interval {
        Interval::around(
            Duration::from_secs(NOW),
            Duration::from_secs(60),
            Duration::from_secs(60),
        )
    }

    fn settings() -> Settings {
        let mut settings = Settings::new(network_parameters());
        settings.change_address = Some(wallet_address());
        settings.reference_utxo = Some(reference_utxo());
        settings
    }

    /// A queue viewing `channels`, the nth at `input(n, 0)`.
    fn queue_with(channels: &[Channel]) -> Queue {
        let mut queue = Queue::new(settings());
        let view: Utxos = channels
            .iter()
            .enumerate()
            .map(|(n, c)| (input(n as u8, 0), output(c)))
            .collect();
        queue.replace_view(&view);
        queue
    }

    fn opened(tag: u8, amount: u64) -> Channel {
        channel(tag, amount, Stage::Opened(0, vec![]))
    }

    /// Closed, with the close period elapsed before `NOW`.
    fn elapsed(tag: u8) -> Channel {
        channel(
            tag,
            10_000_000,
            Stage::Closed(0, vec![], Duration::from_secs(NOW - 3_600)),
        )
    }

    #[test]
    fn the_view_holds_only_channels() {
        let mut queue = Queue::new(settings());
        let mut view = fuel(10_000_000);
        view.insert(input(0, 0), output(&opened(1, 5_000_000)));
        queue.replace_view(&view);
        assert_eq!(queue.channels().len(), 1);
        assert!(queue.channels().contains_key(&input(0, 0)));
    }

    #[test]
    fn propose_refuses_what_no_interval_could_allow() {
        let mut queue = queue_with(&[opened(1, 5_000_000)]);
        assert!(matches!(
            queue.propose_input(input(9, 0), Want::Close),
            Err(Error::MissingChannel)
        ));
        assert!(matches!(
            queue.propose_input(input(0, 0), Want::End),
            Err(Error::Step(step::Error::Pair { .. }))
        ));
        assert!(matches!(
            queue.propose_input(input(0, 0), Want::Add { amount: 0 }),
            Err(Error::Step(step::Error::NoStep))
        ));
        assert!(queue.wants().is_empty());
    }

    #[test]
    fn propose_leaves_time_bounds_to_the_pick() {
        let mut queue = queue_with(&[opened(1, 5_000_000)]);
        // Close needs an upper bound, which only the pick brings.
        queue.propose_input(input(0, 0), Want::Close).unwrap();
        assert_eq!(queue.wants().len(), 1);
    }

    #[test]
    fn a_keytag_follows_the_channel_to_its_successor() {
        let channel = opened(1, 5_000_000);
        let mut queue = queue_with(std::slice::from_ref(&channel));
        let r = Ref::ByKeytag(channel.keytag());
        queue.propose(r.clone(), Want::Close).unwrap();
        assert_eq!(queue.resolve(&r), Some(input(0, 0)));

        queue.replace_view(&Utxos::from([(input(7, 1), output(&channel))]));
        assert_eq!(queue.resolve(&r), Some(input(7, 1)));
    }

    #[test]
    fn spent_inputs_take_their_pinned_wants_but_not_keytag_ones() {
        let (a, b) = (opened(1, 5_000_000), opened(2, 5_000_000));
        let mut queue = queue_with(&[a, b.clone()]);
        queue.propose_input(input(0, 0), Want::Close).unwrap();
        queue
            .propose_keytag(b.keytag(), Want::Add { amount: 1 })
            .unwrap();

        let dropped = queue.forget_spent(&BTreeSet::from([input(0, 0), input(1, 0)]));
        assert_eq!(dropped.len(), 1);
        assert!(dropped.contains_key(&Ref::ByInput(input(0, 0))));
        assert!(queue.channels().is_empty());
        assert_eq!(
            queue.wants().len(),
            1,
            "the keytag want waits for a successor"
        );
        assert_eq!(queue.evict_invalid().len(), 1, "until it's judged gone");
    }

    #[test]
    fn pick_takes_the_most_urgent_first_and_stops_at_the_budget() {
        let mut queue = queue_with(&[opened(1, 5_000_000), elapsed(2)]);
        queue
            .propose_input(input(0, 0), Want::Add { amount: 1_000_000 })
            .unwrap();
        queue.propose_input(input(1, 0), Want::Elapse).unwrap();

        // Room for the elapse only, which outranks the add.
        let elapse = elapsed(2).resolve(Want::Elapse, &interval()).unwrap();
        let one = will_bytes(&elapse) + SIGNER_BYTES + VKEY_WITNESS_BYTES;
        queue.pick_within(interval(), one, BTreeSet::new()).unwrap();
        let picked: Vec<&str> = queue.picked_wills().values().map(Will::label).collect();
        assert_eq!(picked, vec!["Elapse"]);
        assert_eq!(queue.wants().len(), 1, "the add stays staged");

        queue.unpick();
        assert_eq!(queue.wants().len(), 2);
        queue.pick(interval()).unwrap();
        assert_eq!(queue.picked_wills().len(), 2);
    }

    #[test]
    fn pick_leaves_what_the_interval_cannot_serve() {
        // Not yet elapsed: an elapse waits.
        let closed = channel(
            1,
            10_000_000,
            Stage::Closed(0, vec![], Duration::from_secs(NOW + 3_600)),
        );
        let mut queue = queue_with(&[closed, opened(2, 5_000_000)]);
        queue.propose_input(input(0, 0), Want::Elapse).unwrap();
        assert!(matches!(queue.pick(interval()), Err(BuildError::Empty)));

        queue.propose_input(input(1, 0), Want::Close).unwrap();
        queue.pick(interval()).unwrap();
        assert_eq!(queue.picked_wills().len(), 1);
        assert_eq!(queue.wants().len(), 1, "the elapse is still staged");
        assert!(matches!(
            queue.pick(interval()),
            Err(BuildError::AlreadyPicked)
        ));
    }

    #[test]
    fn excluded_channels_wait() {
        let mut queue = queue_with(&[opened(1, 5_000_000)]);
        queue.propose_input(input(0, 0), Want::Close).unwrap();
        assert!(matches!(
            queue.pick_within(
                interval(),
                BuildConfig::default().max_tx_size,
                BTreeSet::from([input(0, 0)])
            ),
            Err(BuildError::Empty)
        ));
    }

    #[test]
    fn an_open_builds_and_flies_until_finalized() {
        let mut queue = Queue::new(settings());
        assert!(queue.add_open(opened(1, 20_000_000)));
        assert!(
            !queue.add_open(opened(1, 30_000_000)),
            "same keytag replaces"
        );

        let tx = queue
            .pick_and_build(interval(), &fuel(100_000_000), &Utxos::new())
            .unwrap();
        assert!(queue.opens().is_empty());
        assert_eq!(queue.in_flight().count(), 1);
        assert!(queue.picked_opens().is_empty());

        assert!(queue.finalize(&tx.id()).is_some());
        assert_eq!(queue.in_flight().count(), 0);
        assert!(!queue.has_staged());
    }

    #[test]
    fn a_rolled_back_batch_is_restaged_under_newer_work() {
        let mut queue = Queue::new(settings());
        queue.add_open(opened(1, 20_000_000));
        let tx = queue
            .pick_and_build(interval(), &fuel(100_000_000), &Utxos::new())
            .unwrap();

        queue.add_open(opened(1, 25_000_000));
        assert!(queue.rollback(&tx.id()));
        assert!(!queue.rollback(&tx.id()));
        let staged: Vec<u64> = queue.opens().values().map(Channel::amount).collect();
        assert_eq!(staged, vec![25_000_000], "the newer open wins");
    }

    #[test]
    fn a_step_builds_against_the_validator() {
        let mut queue = queue_with(&[opened(1, 5_000_000)]);
        queue
            .propose_input(input(0, 0), Want::Add { amount: 1_000_000 })
            .unwrap();
        queue.pick(interval()).unwrap();
        assert_eq!(queue.picked_gain(), -1_000_000);
        assert_eq!(queue.picked_signers(), vec![vk(CONSUMER).into()]);
        queue.build(&fuel(100_000_000), &Utxos::new()).unwrap();
    }

    #[test]
    fn a_step_needs_the_reference_script() {
        let mut queue = queue_with(&[opened(1, 5_000_000)]);
        queue.settings_mut().reference_utxo = None;
        queue.propose_input(input(0, 0), Want::Close).unwrap();
        queue.pick(interval()).unwrap();
        assert!(matches!(
            queue.build(&fuel(100_000_000), &Utxos::new()),
            Err(BuildError::MissingReference)
        ));
    }

    #[test]
    fn a_sent_step_blocks_its_channel_until_it_settles() {
        let mut queue = queue_with(&[opened(1, 5_000_000)]);
        queue
            .propose_keytag(opened(1, 0).keytag(), Want::Close)
            .unwrap();
        let tx = queue
            .pick_and_build(interval(), &fuel(100_000_000), &Utxos::new())
            .unwrap();
        // Staged again on the same channel: it waits for the sent tx.
        queue
            .propose_keytag(opened(1, 0).keytag(), Want::Add { amount: 1 })
            .unwrap();
        assert!(matches!(queue.pick(interval()), Err(BuildError::Empty)));
        let blocked = queue.blocked(&interval());
        assert!(matches!(blocked[..], [(_, Blocked::InFlight(id))] if id == tx.id()));
        // Same view: not landed. The channel in a utxo the tx made: landed.
        assert!(queue.settle().is_empty());
        let closed = channel(
            1,
            5_000_000,
            Stage::Closed(0, vec![], Duration::from_secs(NOW)),
        );
        queue.replace_view(&Utxos::from([(Input::new(tx.id(), 0), output(&closed))]));
        assert_eq!(queue.settle(), vec![tx.id()]);
        assert_eq!(queue.in_flight().count(), 0);
    }

    #[test]
    fn an_open_settles_when_its_channel_shows_and_a_spend_when_its_utxo_goes() {
        let mut queue = Queue::new(settings());
        queue.add_open(opened(1, 20_000_000));
        let open = queue
            .pick_and_build(interval(), &fuel(100_000_000), &Utxos::new())
            .unwrap();
        assert!(queue.settle().is_empty(), "nothing spent, nothing made yet");
        // Seen only after the adaptor stepped it: in a utxo another tx made, it still landed.
        queue.replace_view(&Utxos::from([(
            input(7, 0),
            output(&opened(1, 15_000_000)),
        )]));
        assert_eq!(queue.settle(), vec![open.id()]);

        let mut queue = queue_with(&[elapsed(2)]);
        queue.propose_input(input(0, 0), Want::Elapse).unwrap();
        let end = queue
            .pick_and_build(interval(), &fuel(100_000_000), &Utxos::new())
            .unwrap();
        queue.replace_view(&Utxos::new());
        assert_eq!(queue.settle(), vec![end.id()]);
        assert_ne!(open.id(), end.id());
    }

    #[test]
    fn saved_work_round_trips_and_restores() {
        let mut queue = queue_with(&[opened(1, 5_000_000), elapsed(2)]);
        queue.propose_input(input(1, 0), Want::Elapse).unwrap();
        queue
            .pick_and_build(interval(), &fuel(100_000_000), &Utxos::new())
            .unwrap();
        queue
            .propose_keytag(opened(1, 0).keytag(), Want::Close)
            .unwrap();
        queue.add_open(opened(3, 20_000_000));
        let saved = queue.save();

        let back: Saved = minicbor::decode(&minicbor::to_vec(&saved).unwrap()).unwrap();
        assert_eq!(back, saved);
        #[cfg(feature = "serde")]
        {
            let json = serde_json::to_string(&saved).unwrap();
            assert_eq!(serde_json::from_str::<Saved>(&json).unwrap(), saved);
        }

        let mut fresh = queue_with(&[opened(1, 5_000_000), elapsed(2)]);
        fresh.restore(back);
        assert_eq!(fresh.wants().len(), 1);
        assert_eq!(fresh.opens().len(), 1);
        assert_eq!(fresh.in_flight().count(), 1);
        assert_eq!(fresh.save(), saved);
    }

    #[test]
    fn back_off_shrinks_by_the_overrun_and_always_by_something() {
        assert_eq!(back_off(10_000, 20_000, 10_000), 4_750);
        assert_eq!(back_off(100, 101, 100), 94);
        assert_eq!(back_off(100, 100, 100), 95);
        assert_eq!(back_off(2, 1_000, 1), 1);
        assert_eq!(back_off(1, 1_000, 1), 1);
    }
}
