//! A consumer's session: the stateful instance over what it keeps.
//!
//! Fat context, thin methods. The session holds everything an operation
//! needs — the config, the cache, the cheque book, the signing key, the chain
//! connector, the live adaptor clients — so each method is little more than
//! "look up the right client, check, act, record":
//!
//! - [`l1::Client`] and [`l2::Client`] stay as they are: stateless, and usable
//!   on their own. The session wraps them.
//! - Four things are kept. The cheque book, by its [`BookKeeper`], is the one that
//!   matters: its changes are handed to an `on_change` *before* they are applied, so a
//!   platform can append each durably, and if that fails the operation fails. The
//!   [`Config`] (the adaptors we know), the [`Cache`] (what we've learned: adaptor infos, a
//!   snapshot per channel) and the [`History`] (activity logs) are conveniences: mutated
//!   directly, and saved by the caller whenever it likes ([`Session::config`],
//!   [`Session::cache`], [`Session::history`]).
//! - An adaptor is its url. [`Session::sync_info`] asks it who it is;
//!   [`Session::sync_l1`] scans the chain for our channels and matches each to
//!   the known adaptor with its key. Where that isn't exactly one, the caller
//!   is told, and chooses with [`Session::select`].
//! - Channels are addressed by [`Keytag`] (our key, and the channel's tag), so one session
//!   can serve several keys. Which keys are ours is the [`Keyring`], and a scan of the chain
//!   keeps only channels of those.
//!
//! The keyring and the wallet are constructor arguments, and their keys are never recorded.

use crate::{
    Adaptor,
    adaptor::Error as AdaptorError,
    book_keeper::BookKeeper,
    cache::{Cache, Info, L1Snapshot, L2Snapshot, Resolution, Snapshot},
    config::Config,
    core::{Address, Credential, Duration, Hash, Keytag, Lock, SquashBody, Tag, address::kind},
    history::{Entry, Event, History, StageKind, TxKind, Via},
    keyring::Keyring,
    l1::{self, Intent, OpenIntent, Submission},
    l2,
    queue::{InFlight, Open, Queued},
    signer::Signer,
};
use anyhow::{Result, anyhow, bail};
use cardano_connector::CardanoConnector;
use cardano_wallet::Wallet;
use http_client::{Transport, codec};
use konduit_core::VerifyingKey;
use konduit_l2_dto::{commit, info, quote, squash};
use konduit_tx2::{Interval, Queue};
use std::collections::{BTreeMap, BTreeSet};

/// How to reach an adaptor, given its url.
type Http<T> = Box<dyn Fn(&str) -> http_client::Client<T, codec::Json>>;

/// What's queued, picked into a tx ([`Session::pick_queued`]): not yet built or signed.
pub struct Picked {
    queue: Queue,
    /// The steps that go in.
    pub steps: BTreeMap<Keytag, Intent>,
    /// The opens that go in.
    pub opens: BTreeMap<Keytag, Open>,
    /// What stays queued, and why.
    pub kept: Vec<Held>,
}

/// Something queued that can't go in a tx now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub keytag: Keytag,
    /// `open`, or the step's label.
    pub what: &'static str,
    pub why: String,
}

impl std::fmt::Display for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}: {}", self.what, self.keytag, self.why)
    }
}

/// Why `intent`, staged on `keytag` in `queue`, wasn't picked under `interval`: what the step
/// itself says, else (it would go) that the tx had no room for it.
fn not_now(queue: &Queue, keytag: &Keytag, intent: Intent, interval: &Interval) -> String {
    let channel = queue.channels().values().find(|c| &c.keytag() == keytag);
    match channel.map(|c| c.resolve(intent.want(), interval)) {
        Some(Err(e)) => e.to_string(),
        Some(Ok(_)) => "no room in this tx".to_string(),
        None => "not on chain".to_string(),
    }
}

/// What [`Session::sync_l1`] made of one channel.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct ChannelStatus {
    pub keytag: Keytag,
    pub tag: Tag,
    /// The adaptor the channel is with, by key, as the chain says.
    pub adaptor_key: VerifyingKey,
    pub stage: String,
    pub amount: u64,
    /// Which known adaptor serves it. Not settled if ambiguous, or missing.
    pub resolution: Resolution,
    /// The stage as the datum has it, deadlines and all (what `stage` labels).
    #[cfg_attr(feature = "serde", serde(skip))]
    pub datum_stage: konduit_core::Stage,
}

/// The outcome of [`Session::sync_l1`].
#[derive(Debug, Clone, Default)]
pub struct L1Sync {
    pub channels: Vec<ChannelStatus>,
    /// Known adaptors that couldn't be reached to learn their key, and why. A channel
    /// of theirs would show as missing, or ambiguous, for want of them.
    pub unreachable: Vec<(String, String)>,
}

pub struct Session<C: CardanoConnector, T: Transport, W: Wallet> {
    /// Only a convenience: mutated directly, and saved by the caller whenever it likes.
    config: Config,
    /// Only a convenience: mutated directly, and saved by the caller whenever it likes.
    cache: Cache,
    /// Only a convenience: mutated directly, and saved by the caller whenever it likes.
    history: History,
    /// What's queued for L1. The user's intent: saved by the caller, not rebuilt from the chain.
    queued: Queued,
    /// The cheques we've signed, kept by its own guard.
    book: BookKeeper,
    /// The keys we sign with, and so which channels are ours: held, never recorded.
    keyring: Keyring,
    /// Who pays for transactions: fuel, collateral, change, submission. Not the keyring:
    /// the key that owns a channel need not be the one that pays for stepping it.
    wallet: W,
    connector: C,
    http: Http<T>,
    /// Where the konduit validator is deployed, if it's been said. Otherwise
    /// the adaptor's `/info` is asked.
    host_address: Option<Address<kind::Shelley>>,
    stake_credential: Option<Credential>,
    /// Live clients, by url, for adaptors we've talked to this run.
    adaptors: Vec<(String, Adaptor<T>)>,
    l1_tuning: l1::Tuning,
}

impl<C, T, W> Session<C, T, W>
where
    C: CardanoConnector,
    T: Transport,
    T::Error: Into<anyhow::Error>,
    W: Wallet,
{
    pub fn new(
        config: Config,
        cache: Cache,
        book: BookKeeper,
        keyring: Keyring,
        wallet: W,
        connector: C,
        http: impl Fn(&str) -> http_client::Client<T, codec::Json> + 'static,
    ) -> Self {
        Self {
            config,
            cache,
            history: History::default(),
            queued: Queued::default(),
            book,
            keyring,
            wallet,
            connector,
            http: Box::new(http),
            host_address: None,
            stake_credential: None,
            adaptors: Vec::new(),
            l1_tuning: l1::Tuning::default(),
        }
    }

    /// How L1 txs are made. Default: [`l1::Tuning::default`].
    pub fn set_l1_tuning(&mut self, tuning: l1::Tuning) {
        self.l1_tuning = tuning;
    }

    pub fn l1_tuning(&self) -> &l1::Tuning {
        &self.l1_tuning
    }

    /// Where the konduit validator is deployed. If never said, an adaptor's `/info` is asked.
    pub fn set_host_address(&mut self, host_address: Address<kind::Shelley>) {
        self.host_address = Some(host_address);
    }

    pub fn with_stake_credential(mut self, stake_credential: Option<Credential>) -> Self {
        self.stake_credential = stake_credential;
        self
    }

    /// The activity logs to add to. Default: an empty [`History`].
    pub fn with_history(mut self, history: History) -> Self {
        self.history = history;
        self
    }

    /// What's queued for L1, as last saved. Default: nothing.
    pub fn with_queued(mut self, queued: Queued) -> Self {
        self.queued = queued;
        self
    }

    pub fn queued(&self) -> &Queued {
        &self.queued
    }

    pub fn keyring(&self) -> &Keyring {
        &self.keyring
    }

    /// Add and remove keys here.
    pub fn keyring_mut(&mut self) -> &mut Keyring {
        &mut self.keyring
    }

    pub fn book(&self) -> &BookKeeper {
        &self.book
    }

    // ---- config ---------------------------------------------------------

    /// The adaptors we know: [`Config::urls`] for all, [`Config::get`] for one.
    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn add_adaptor(&mut self, url: &str) -> Result<()> {
        let url = Config::normalize(url);
        if url.is_empty() {
            bail!("an adaptor needs a url");
        }
        self.config.add(&url);
        Ok(())
    }

    /// Forgets an adaptor, and everything cached of it, including any channel's choice of it.
    pub fn del_adaptor(&mut self, url: &str) -> Result<()> {
        let url = Config::normalize(url);
        self.config.del(&url);
        self.adaptors.retain(|(u, _)| *u != url);
        self.cache.forget(&url);
        Ok(())
    }

    // ---- cache ----------------------------------------------------------

    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    // ---- history --------------------------------------------------------

    pub fn history(&self) -> &History {
        &self.history
    }

    /// Hands over every history entry, oldest first, and keeps none: for callers that store
    /// them their own way. Numbering carries on.
    pub fn drain_history(&mut self) -> Vec<Entry> {
        self.history.drain()
    }

    /// Drops history entries older than `before`; returns how many went.
    pub fn prune_history(&mut self, before: Duration) -> usize {
        self.history.prune(before)
    }

    /// Keeps only the latest `n` history entries; returns how many went.
    pub fn prune_history_to(&mut self, n: usize) -> usize {
        self.history.prune_to(n)
    }

    /// Whoever waited on `txid` (a `waiter::Waiter`, say) gave up on it:
    /// record it dead.
    pub fn give_up(&mut self, txid: Hash<32>) {
        log(&mut self.history, Event::Dead { txid });
    }

    /// Records the cheques the book has dropped without our seeing them resolved.
    fn note_timeouts(&mut self) {
        let book = &self.book;
        self.history
            .time_out(l2::now(), |lock| book.get(lock).is_some());
    }

    /// Asks the adaptor at `url` (which must be in the config) who it is and on what terms,
    /// and remembers the answer.
    pub async fn sync_info(&mut self, url: &str) -> Result<info::Response> {
        let url = Config::normalize(url);
        if !self.config.contains(&url) {
            bail!("{url} is not a known adaptor; add it first");
        }
        let adaptor = Adaptor::new((self.http)(&url), None).await?;
        let info = adaptor.info().clone();

        self.cache.insert_info(
            &url,
            Info {
                fetched_at: l2::now(),
                response: info.clone(),
            },
        );

        self.adaptors.retain(|(u, _)| *u != url);
        self.adaptors.push((url, adaptor));
        Ok(info)
    }

    /// Chooses which adaptor serves the channel `keytag`. The adaptor must be known, its info
    /// cached, and, if the channel has been seen on chain, hold the key the chain names.
    pub fn select(&mut self, keytag: &Keytag, url: &str) -> Result<()> {
        let url = Config::normalize(url);
        if !self.config.contains(&url) {
            bail!("{url} is not a known adaptor; add it first");
        }
        let key = self
            .cache
            .info(&url)
            .ok_or_else(|| anyhow!("nothing is known of {url} yet; sync its info first"))?
            .adaptor_key();

        let keytag = keytag.clone();
        let mut snapshot = match self.cache.snapshot(&keytag) {
            Some(known) if known.adaptor_key != key => bail!(
                "channel {keytag} is with adaptor {:?}, but {url} says it is {key:?}",
                known.adaptor_key
            ),
            Some(known) => known.clone(),
            None => Snapshot::new(key),
        };
        snapshot.adaptor = Some(url);
        self.cache.insert_snapshot(keytag, snapshot);
        Ok(())
    }

    // ---- l1 -------------------------------------------------------------

    fn l1(&self) -> l1::Client<'_, C> {
        l1::Client::with_tuning(&self.connector, self.l1_tuning.clone())
    }

    /// Scans the chain for our channels (those of any key on the keyring), and matches each to
    /// the known adaptor with its key.
    ///
    /// Adaptors we've never heard from are asked first (those already cached are not: use
    /// [`Self::sync_info`] to refresh). A channel is settled if exactly one known adaptor
    /// has its key, or several do and an earlier choice is still among them. Otherwise it
    /// comes back ambiguous or missing, for the caller to put to the user.
    pub async fn sync_l1(&mut self) -> Result<L1Sync> {
        if self.keyring.is_empty() {
            bail!("the keyring is empty, so no channel is ours to look for");
        }

        let mut unreachable = Vec::new();
        for url in self.config.urls().to_vec() {
            if self.cache.info(&url).is_none()
                && let Err(e) = self.sync_info(&url).await
            {
                unreachable.push((url, format!("{e:#}")));
            }
        }

        let keyring = &self.keyring;
        let channels: Vec<_> = self
            .l1()
            .channels(|key| keyring.has(key), self.stake_credential.as_ref())
            .await?
            .collect();

        let now = l2::now();
        let mut seen = BTreeSet::new();
        let mut statuses = Vec::new();
        for (out_ref, channel) in channels {
            let keytag = channel.keytag();
            let adaptor_key = channel.constants().sub_vkey;
            let stage = channel.stage().label().to_string();
            let amount = channel.amount();

            let prior = self.cache.snapshot(&keytag).cloned();
            let resolution = self.cache.resolve(&self.config, &keytag, &adaptor_key);

            if prior
                .as_ref()
                .and_then(|p| p.l1.as_ref())
                .is_none_or(|p| p.out_ref != out_ref)
            {
                log(
                    &mut self.history,
                    Event::Observed {
                        keytag: keytag.clone(),
                        stage: StageKind::from(channel.stage()),
                        amount,
                        txid: out_ref.transaction_id(),
                    },
                );
            }
            // What the adaptor showed stands, unless the chain names another adaptor.
            let l2 = prior
                .filter(|p| p.adaptor_key == adaptor_key)
                .and_then(|p| p.l2);
            self.cache.insert_snapshot(
                keytag.clone(),
                Snapshot {
                    adaptor_key,
                    adaptor: resolution.adaptor().map(str::to_string),
                    l1: Some(L1Snapshot {
                        stage: stage.clone(),
                        amount,
                        out_ref,
                        seen_at: now,
                    }),
                    l2,
                },
            );

            seen.insert(keytag.clone());
            statuses.push(ChannelStatus {
                keytag,
                tag: channel.constants().tag.clone(),
                adaptor_key,
                stage,
                amount,
                resolution,
                datum_stage: channel.stage().clone(),
            });
        }

        // What the chain no longer shows is no longer a channel.
        let gone: Vec<Keytag> = self
            .cache
            .snapshots()
            .map(|(k, _)| k.clone())
            .filter(|k| !seen.contains(k))
            .collect();
        for keytag in gone {
            // Only a channel the chain once showed is gone from it.
            if let Some(l1) = self.cache.snapshot(&keytag).and_then(|s| s.l1.as_ref()) {
                let txid = l1.out_ref.transaction_id();
                log(
                    &mut self.history,
                    Event::Gone {
                        keytag: keytag.clone(),
                        txid,
                    },
                );
            }
            self.cache.remove_snapshot(&keytag);
        }

        // A queued tx has landed once every channel it touches is in a utxo it made, or, for
        // a step, gone (an elapse or end makes none). An open not seen yet is still in flight.
        let cache = &self.cache;
        self.queued.settle(|tx| {
            let made = |k: &Keytag| {
                cache
                    .snapshot(k)
                    .and_then(|s| s.l1.as_ref())
                    .map(|l1| l1.out_ref.transaction_id() == tx.txid)
            };
            tx.steps.keys().all(|k| made(k).unwrap_or(true))
                && tx.opens.keys().all(|k| made(k).unwrap_or(false))
        });

        Ok(L1Sync {
            channels: statuses,
            unreachable,
        })
    }

    /// Where the validator is deployed: as said, else as the adaptor at `url` (or any we've
    /// heard from) says.
    fn host_address_for(&self, url: Option<&str>) -> Result<Address<kind::Shelley>> {
        if let Some(address) = &self.host_address {
            return Ok(address.clone());
        }
        let cached = match url {
            Some(url) => self.cache.info(url),
            None => self.cache.infos().next().map(|(_, c)| c),
        }
        .ok_or_else(|| anyhow!("no host address: where is the validator deployed? sync an adaptor's info, or give it"))?;
        Address::try_from(cached.response.tx_help.host_address.as_str())
    }

    // ---- l1 queue ---------------------------------------------------------

    /// Queues opening the channel `keytag` (so, with its key) with the adaptor at `url`, on the
    /// terms it states now: asked afresh, whatever is cached, and kept with the open, so what
    /// is submitted is what was queued. Signs and submits nothing.
    pub async fn queue_open(&mut self, url: &str, keytag: &Keytag, amount: u64) -> Result<Open> {
        let url = Config::normalize(url);
        if self.queued.opens.contains_key(keytag) {
            bail!("channel {keytag} is already queued to open");
        }
        if self.cache.snapshot(keytag).is_some_and(|s| s.l1.is_some()) {
            bail!("channel {keytag} is already on chain");
        }
        let info = self.sync_info(&url).await?;
        let params = &info.channel_parameters;
        let open = Open {
            adaptor: url,
            adaptor_key: params.adaptor_key,
            close_period_ms: u64::from(params.close_period),
            amount,
        };
        self.queued.opens.insert(keytag.clone(), open.clone());
        Ok(open)
    }

    /// Queues `intent` on our channel `keytag`, if the chain shows a stage that can take it
    /// (a time bound waits for the submit). Replaces a step queued for it before. Signs and
    /// submits nothing.
    pub async fn queue_step(&mut self, keytag: &Keytag, intent: Intent) -> Result<()> {
        let (key, tag) = keytag.split();
        let url = self.url_of(keytag)?;
        let mut queue = self.stage(Some(&url)).await?;
        l1::stage(&mut queue, &key, vec![], &BTreeMap::from([(tag, intent)]))?;
        self.queued.steps.insert(keytag.clone(), intent);
        Ok(())
    }

    /// Drops what's queued for `keytag`; true if there was something.
    pub fn unqueue(&mut self, keytag: &Keytag) -> bool {
        self.queued.drop_channel(keytag)
    }

    /// Drops everything queued, and forgets every in-flight tx. Returns what it was.
    pub fn unqueue_all(&mut self) -> Queued {
        std::mem::take(&mut self.queued)
    }

    /// Forgets the in-flight tx `txid` (it won't land: its channels may be picked again).
    pub fn forget(&mut self, txid: &Hash<32>) -> bool {
        self.queued.forget(txid)
    }

    /// Picks what's queued into a tx, as of now: what goes in, and what stays queued and why
    /// (a tx of ours in flight on it, a stage that changed, a time bound not met). Fails if
    /// nothing can go in. Build, sign and submit it with [`Session::submit_queued`].
    pub async fn pick_queued(&self) -> Result<Picked> {
        if self.queued.is_empty() {
            bail!("nothing is queued");
        }
        let url = self
            .queued
            .steps
            .keys()
            .find_map(|k| self.url_of(k).ok())
            .or_else(|| self.queued.opens.values().next().map(|o| o.adaptor.clone()));
        let mut queue = self.stage(url.as_deref()).await?;

        let mut kept = Vec::new();
        let mut staged = BTreeMap::new();
        for (keytag, intent) in &self.queued.steps {
            if let Some(tx) = self.queued.busy(keytag) {
                kept.push(Held {
                    keytag: keytag.clone(),
                    what: intent.label(),
                    why: format!("tx {} is in flight on it", tx.txid),
                });
                continue;
            }
            let (key, tag) = keytag.split();
            match l1::stage(&mut queue, &key, vec![], &BTreeMap::from([(tag, *intent)])) {
                Ok(()) => {
                    staged.insert(keytag.clone(), *intent);
                }
                Err(e) => kept.push(Held {
                    keytag: keytag.clone(),
                    what: intent.label(),
                    why: e.to_string(),
                }),
            }
        }
        for (keytag, open) in &self.queued.opens {
            if let Some(tx) = self.queued.busy(keytag) {
                kept.push(Held {
                    keytag: keytag.clone(),
                    what: "open",
                    why: format!("tx {} is in flight on it", tx.txid),
                });
                continue;
            }
            let (key, tag) = keytag.split();
            let intent = OpenIntent {
                tag,
                sub_vkey: open.adaptor_key,
                close_period: Duration::from_millis(open.close_period_ms),
                amount: open.amount,
            };
            l1::stage(&mut queue, &key, vec![intent], &BTreeMap::new())?;
        }

        let interval = l1::window(self.l1_tuning.window);
        match queue.pick(interval.clone()) {
            Ok(()) => {}
            Err(konduit_tx2::queue::BuildError::Empty) => {
                // Why each staged step can't go in now: its time bound, as the step says.
                for (keytag, intent) in &staged {
                    kept.push(Held {
                        keytag: keytag.clone(),
                        what: intent.label(),
                        why: not_now(&queue, keytag, *intent, &interval),
                    });
                }
                let why: Vec<String> = kept.iter().map(Held::to_string).collect();
                bail!("nothing queued can go in a tx now: {}", why.join("; "));
            }
            Err(e) => return Err(e.into()),
        }

        let picked_steps: BTreeSet<Keytag> = queue
            .picked_wills()
            .keys()
            .filter_map(|input| Some(queue.channels().get(input)?.keytag()))
            .collect();
        let mut steps = BTreeMap::new();
        for (keytag, intent) in staged {
            if picked_steps.contains(&keytag) {
                steps.insert(keytag, intent);
            } else {
                kept.push(Held {
                    why: not_now(&queue, &keytag, intent, &interval),
                    keytag,
                    what: intent.label(),
                });
            }
        }
        let opens = queue
            .picked_opens()
            .keys()
            .filter_map(|k| Some((k.clone(), self.queued.opens.get(k)?.clone())))
            .collect();
        Ok(Picked {
            queue,
            steps,
            opens,
            kept,
        })
    }

    /// Builds what `picked` holds, signs it (wallet, and every keyring key it needs) and
    /// submits it. What it carried leaves the queue and is in flight until a scan of the chain
    /// shows it landed; an open's adaptor is chosen for the channel.
    pub async fn submit_queued(&mut self, picked: Picked) -> Result<Submission> {
        let Picked {
            queue,
            steps,
            opens,
            ..
        } = picked;
        let submission = self.submit(queue).await?;
        for keytag in steps.keys() {
            self.queued.steps.remove(keytag);
        }
        for (keytag, open) in &opens {
            self.queued.opens.remove(keytag);
            // It will be on chain: remember who serves it, until a scan shows it.
            self.select(keytag, &open.adaptor)?;
        }
        self.queued.in_flight.push(InFlight {
            txid: submission.txid,
            steps,
            opens,
        });
        Ok(submission)
    }

    /// A queue over every channel one of our keys is party to, as consumer or adaptor, paid
    /// for by the wallet. What can be staged on each follows from which of its keys we hold
    /// (see [`konduit_tx2::Channel::can`]). Stage on it, pick, then [`Session::submit`].
    ///
    /// The validator is looked for at the host address, or at `url`'s if none is set.
    pub async fn stage(&self, url: Option<&str>) -> Result<Queue> {
        let host_address = self.host_address_for(url)?;
        let mut queue = self
            .l1()
            .queue(&self.wallet, self.stake_credential.as_ref(), &host_address)
            .await?;
        let keyring = &self.keyring;
        queue.keep_if(|channel| {
            let constants = channel.constants();
            keyring.has(&constants.add_vkey) || keyring.has(&constants.sub_vkey)
        });
        Ok(queue)
    }

    /// Builds what `queue` has picked, signs with the wallet and every keyring key it needs,
    /// and submits through the wallet. Fails, submitting nothing, if a key that must sign is
    /// not on the keyring. Returns the tx id and the channels it touches.
    pub async fn submit(&mut self, mut queue: Queue) -> Result<Submission> {
        let signers = queue.picked_signers();
        let (mut tx, wallet_vk) = self.l1().build(&mut queue, &self.wallet).await?;
        for signer in signers.into_iter().filter(|s| s != &wallet_vk) {
            let key = VerifyingKey::from(signer);
            let signature = self.keyring.sign(&key, tx.id().as_ref()).await?;
            tx.add_witness(signer, cardano_sdk::Signature::from(signature));
        }
        let keytags = l1::touched(&queue, &tx.id());
        let txid = self.wallet.submit(&tx).await?;
        Ok(self.submitted(TxKind::Staged, Submission { txid, keytags }))
    }

    /// Records a submission.
    fn submitted(&mut self, kind: TxKind, submission: Submission) -> Submission {
        log(
            &mut self.history,
            Event::Submitted {
                kind,
                keytags: submission.keytags.clone(),
                txid: submission.txid,
            },
        );
        submission
    }

    // ---- l2 -------------------------------------------------------------

    /// The url of the adaptor chosen to serve `keytag`.
    fn url_of(&self, keytag: &Keytag) -> Result<String> {
        match self.cache.snapshot(keytag) {
            None => {
                bail!("channel {keytag} is not known; sync with the chain, or select its adaptor")
            }
            Some(snapshot) => {
                let url = snapshot.adaptor.clone().ok_or_else(|| {
                    anyhow!("no adaptor is chosen for channel {keytag}; select one")
                })?;
                // A choice of an adaptor we no longer know is no choice.
                if !self.config.contains(&url) {
                    bail!(
                        "channel {keytag} was served by {url}, which is no longer known; select an adaptor"
                    );
                }
                Ok(url)
            }
        }
    }

    /// The adaptor serving `keytag`, connected.
    async fn serving(&mut self, keytag: &Keytag) -> Result<String> {
        let url = self.url_of(keytag)?;
        if !self.adaptors.iter().any(|(u, _)| *u == url) {
            self.sync_info(&url).await?;
        }
        Ok(url)
    }

    pub async fn quote(
        &mut self,
        keytag: &Keytag,
        rail: &str,
        amount: u64,
        instruction: Vec<u8>,
    ) -> Result<quote::Response> {
        let url = self.serving(keytag).await?;
        let signer = self.keyring.signer(&keytag.split().0)?;
        let quoted = l2_for(&mut self.adaptors, &signer, &url, keytag)?
            .quote(rail, amount, instruction)
            .await?;
        Ok(quoted)
    }

    /// Commits `quote`. Refused if `lock` was already signed for another cheque; the same
    /// cheque may be signed again. The stub is on record before the cheque leaves.
    pub async fn commit(
        &mut self,
        keytag: &Keytag,
        rail: &str,
        lock: Lock,
        quote: &quote::Response,
        instruction: Vec<u8>,
    ) -> Result<commit::Response> {
        let url = self.serving(keytag).await?;
        let signer = self.keyring.signer(&keytag.split().0)?;
        let outcome = l2_for(&mut self.adaptors, &signer, &url, keytag)?
            .commit(&mut self.book, rail, lock, quote, instruction)
            .await;
        // The commit ran the book's gc, whatever came of it.
        self.note_timeouts();
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(e) => {
                if let Some(AdaptorError::Refused(error)) = AdaptorError::of(&e) {
                    let slug = error.slug.clone();
                    log(
                        &mut self.history,
                        Event::Failed {
                            keytag: keytag.clone(),
                            lock,
                            slug,
                        },
                    );
                }
                return Err(e);
            }
        };
        // The cheque is out: held until a squash exchange says otherwise.
        if let Some(l2) = self.cache.snapshot_mut(keytag).and_then(|s| s.l2.as_mut()) {
            l2.held = l2.held.saturating_add(quote.amount);
        }
        log(
            &mut self.history,
            Event::Committed {
                keytag: keytag.clone(),
                rail: rail.to_string(),
                lock,
                index: quote.index,
                amount: quote.amount,
                fee: quote.fee,
            },
        );
        if outcome.secret().is_some() {
            log(
                &mut self.history,
                Event::Resolved {
                    keytag: keytag.clone(),
                    lock,
                    via: Via::Commit,
                },
            );
        }
        Ok(outcome)
    }

    /// Where the inbound leg stands: what the adaptor expects signed next, and
    /// the unlocked cheques a pending payment has resolved into.
    pub async fn squash_status(&mut self, keytag: &Keytag) -> Result<squash::Response> {
        let url = self.serving(keytag).await?;
        let signer = self.keyring.signer(&keytag.split().0)?;
        l2_for(&mut self.adaptors, &signer, &url, keytag)?
            .squash_status()
            .await
    }

    /// Signs and offers a squash.
    pub async fn squash(&mut self, keytag: &Keytag, body: SquashBody) -> Result<squash::Response> {
        let url = self.serving(keytag).await?;
        let signer = self.keyring.signer(&keytag.split().0)?;
        l2_for(&mut self.adaptors, &signer, &url, keytag)?
            .squash(body)
            .await
    }

    /// Sends the null squash: what an adaptor needs from us before it takes a quote or a
    /// cheque on the channel. Returns its answer (to act on, as [`Self::apply_squash`]), and
    /// what came of it: `Squashed` at index 0, amount 0, if accepted (the answer shows it as
    /// the latest squash held, and the cache showed none before), logged as
    /// [`Event::Squashed`]; else `Unchanged` (sent again, a null squash changes nothing: the
    /// adaptor keeps the later squash it holds).
    pub async fn null_squash(
        &mut self,
        keytag: &Keytag,
    ) -> Result<(squash::Response, l2::SquashOutcome)> {
        let known = self.knows_l2(keytag);
        let status = self.squash(keytag, SquashBody::default()).await?;
        if known || !l2::holds_null_squash(&status) {
            return Ok((status, l2::SquashOutcome::Unchanged));
        }
        log(
            &mut self.history,
            Event::Squashed {
                keytag: keytag.clone(),
                index: 0,
                amount: 0,
                resolved: 0,
            },
        );
        let outcome = l2::SquashOutcome::Squashed {
            index: 0,
            amount: 0,
            locks: vec![],
        };
        Ok((status, outcome))
    }

    /// Does the cache show the adaptor holding a squash from us on `keytag`?
    fn knows_l2(&self, keytag: &Keytag) -> bool {
        self.cache
            .snapshot(keytag)
            .is_some_and(|snapshot| snapshot.l2.is_some())
    }

    /// Acts on an adaptor's squash `status`. With `and_confirm`, squashes what it
    /// proposes, accepting only unlocked cheques the book shows we signed.
    /// What was signed: the squash and the unlocked cheques it took in, or nothing.
    pub async fn apply_squash(
        &mut self,
        keytag: &Keytag,
        status: squash::Response,
        and_confirm: bool,
    ) -> Result<l2::SquashOutcome> {
        self.book.gc(l2::now())?;
        self.note_timeouts();

        let url = self.serving(keytag).await?;
        let signer = self.keyring.signer(&keytag.split().0)?;
        let l2::Synced {
            squashed,
            signed,
            standing,
        } = l2_for(&mut self.adaptors, &signer, &url, keytag)?
            .sync_tracked(status, and_confirm, &self.book)
            .await?;
        if let Some(standing) = &standing {
            if let Some(snapshot) = self.cache.snapshot_mut(keytag) {
                snapshot.l2 = Some(L2Snapshot {
                    squash: standing.squash.clone(),
                    held: standing.held,
                    seen_at: l2::now(),
                });
            }
            if signed {
                log(
                    &mut self.history,
                    Event::Squashed {
                        keytag: keytag.clone(),
                        index: standing.squash.index(),
                        amount: standing.squash.amount(),
                        resolved: squashed.len() as u64,
                    },
                );
            }
        }
        for lock in &squashed {
            log(
                &mut self.history,
                Event::Resolved {
                    keytag: keytag.clone(),
                    lock: *lock,
                    via: Via::Squash,
                },
            );
        }
        Ok(match (signed, standing) {
            (true, Some(standing)) => l2::SquashOutcome::Squashed {
                index: standing.squash.index(),
                amount: standing.squash.amount(),
                locks: squashed,
            },
            _ => l2::SquashOutcome::Unchanged,
        })
    }

    /// Asks the adaptor where the channel `keytag` stands, signing and squashing nothing, and
    /// overwrites the snapshot's L2 with it. `None` if the answer doesn't show it.
    pub async fn observe_l2(&mut self, keytag: &Keytag) -> Result<Option<l2::Standing>> {
        let status = self.squash_status(keytag).await?;
        let standing = l2::Standing::from_status(&status);
        if let Some(standing) = &standing
            && let Some(snapshot) = self.cache.snapshot_mut(keytag)
        {
            snapshot.l2 = Some(L2Snapshot {
                squash: standing.squash.clone(),
                held: standing.held,
                seen_at: l2::now(),
            });
        }
        Ok(standing)
    }

    /// Squashes what the adaptor owes us now, unprompted.
    pub async fn sync(&mut self, keytag: &Keytag) -> Result<l2::SquashOutcome> {
        let status = self.squash(keytag, SquashBody::default()).await?;
        self.apply_squash(keytag, status, true).await
    }
}

fn log(history: &mut History, event: Event) {
    history.push(l2::now(), event);
}

/// The l2 client for the channel `keytag`: the adaptor at `url`, speaking as that
/// channel. (An adaptor client speaks as one channel at a time, so this points it
/// at the right one first.)
fn l2_for<'a, T, S>(
    adaptors: &'a mut [(String, Adaptor<T>)],
    signer: &'a S,
    url: &str,
    keytag: &Keytag,
) -> Result<l2::Client<'a, T, S>>
where
    T: Transport,
    T::Error: Into<anyhow::Error>,
    S: Signer,
{
    let adaptor = adaptors
        .iter_mut()
        .find(|(u, _)| u == url)
        .map(|(_, a)| a)
        .ok_or_else(|| anyhow!("adaptor {url} is not connected"))?;
    adaptor.set_keytag(Some(keytag));
    Ok(l2::Client::new(adaptor, signer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Input, KONDUIT_VALIDATOR, Output};
    use cardano_sdk::{Network, ProtocolParameters, Transaction, transaction::state};
    use cardano_wallet::Embedded;
    use konduit_core::{Indexes, Squash, SquashProposal, Stage};
    use konduit_l2_dto::{AdaptorChannelParameters, info::TosInfo, info::TxHelp};
    use konduit_tx2::fixtures;
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };

    const URL: &str = "http://adaptor";

    /// A chain holding only konduit utxos, set by the test.
    #[derive(Default)]
    struct Chain(Mutex<BTreeMap<Input, Output>>);

    impl Chain {
        fn set(&self, utxos: BTreeMap<Input, Output>) {
            *self.0.lock().unwrap() = utxos;
        }
    }

    impl CardanoConnector for Chain {
        fn network(&self) -> Network {
            Network::PREPROD
        }

        async fn health(&self) -> anyhow::Result<String> {
            Ok("ok".into())
        }

        async fn protocol_parameters(&self) -> anyhow::Result<ProtocolParameters> {
            Ok(ProtocolParameters::preprod())
        }

        async fn utxos_at(
            &self,
            payment: &Credential,
            delegation: Option<&Credential>,
        ) -> anyhow::Result<BTreeMap<Input, Output>> {
            if delegation.is_some() || *payment != KONDUIT_VALIDATOR.to_credential() {
                return Ok(BTreeMap::new());
            }
            Ok(self.0.lock().unwrap().clone())
        }

        async fn submit(&self, _: &Transaction<state::ReadyForSigning>) -> anyhow::Result<()> {
            bail!("these tests submit nothing")
        }
    }

    /// An adaptor that answers `/info`, and each squash with the next queued status.
    #[derive(Clone)]
    struct Fake {
        info: Arc<info::Response>,
        squashes: Arc<Mutex<VecDeque<squash::Response>>>,
        /// Each commit's answer: taken, or refused.
        commits: Arc<Mutex<VecDeque<Result<commit::Response, konduit_l2_dto::Error>>>>,
        /// Each quote's answer: a quote, or a bare 400 with this text.
        quotes: Arc<Mutex<VecDeque<Result<quote::Response, &'static str>>>>,
    }

    #[derive(Debug, thiserror::Error)]
    #[error("the fake adaptor has no answer for {0}")]
    struct NoAnswer(String);

    impl Transport for Fake {
        type Error = NoAnswer;

        fn transport(
            &self,
            req: http::Request<Vec<u8>>,
        ) -> impl Future<Output = Result<http::Response<Vec<u8>>, NoAnswer>> + Send {
            let path = req.uri().path().to_string();
            let mut status = 200;
            let body = match path.as_str() {
                "/info" => Ok(serde_json::to_vec(&*self.info).unwrap()),
                "/pay/konduit/squash" => match self.squashes.lock().unwrap().pop_front() {
                    Some(status) => Ok(serde_json::to_vec(&status).unwrap()),
                    None => Err(NoAnswer(path)),
                },
                "/pay/konduit/commit" => match self.commits.lock().unwrap().pop_front() {
                    Some(Ok(outcome)) => Ok(serde_json::to_vec(&outcome).unwrap()),
                    Some(Err(error)) => {
                        status = error.status;
                        Ok(serde_json::to_vec(&error).unwrap())
                    }
                    None => Err(NoAnswer(path)),
                },
                p if p.ends_with("/quote") => match self.quotes.lock().unwrap().pop_front() {
                    Some(Ok(quote)) => Ok(serde_json::to_vec(&quote).unwrap()),
                    Some(Err(text)) => {
                        status = 400;
                        Ok(text.as_bytes().to_vec())
                    }
                    None => Err(NoAnswer(path)),
                },
                _ => Err(NoAnswer(path)),
            };
            async move {
                Ok(http::Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(body?)
                    .unwrap())
            }
        }
    }

    fn info() -> info::Response {
        info::Response {
            tos: TosInfo {
                flat_fee: 1,
                time_margin: Duration::from_secs(60),
                rails: vec!["konduit".into()],
            },
            channel_parameters: AdaptorChannelParameters {
                adaptor_key: fixtures::vk(fixtures::ADAPTOR),
                close_period: Duration::from_secs(3_600),
                tag_length: 1,
            },
            tx_help: TxHelp {
                host_address: "addr_test1qz7n46v3kk40ejh7tjnswk9ax65m97rj74lk6wsllg8twaaa8t5erdd2ln90uh98qavt6d4fktu89atld5apl7swkamsgzr6uc".into(),
                validator: [0; 28],
            },
        }
    }

    type Test = Session<Arc<Chain>, Fake, Embedded<Chain>>;

    fn session() -> (Test, Arc<Chain>, Fake) {
        let chain = Arc::new(Chain::default());
        let fake = Fake {
            info: Arc::new(info()),
            squashes: Arc::default(),
            commits: Arc::default(),
            quotes: Arc::default(),
        };
        let mut config = Config::default();
        config.add(URL);
        let mut keyring = Keyring::new();
        let consumer = keyring.add(cardano_sdk::SigningKey::from(fixtures::CONSUMER));
        assert_eq!(consumer, fixtures::vk(fixtures::CONSUMER));
        let wallet = Embedded::with_key(
            chain.clone(),
            cardano_sdk::SigningKey::from(fixtures::WALLET),
            None,
        );
        let http = fake.clone();
        let session = Session::new(
            config,
            Cache::default(),
            BookKeeper::new(Default::default()),
            keyring,
            wallet,
            chain.clone(),
            move |url| http_client::Client::new(http.clone(), codec::Json, url.to_string()),
        );
        (session, chain, fake)
    }

    fn keytag() -> Keytag {
        fixtures::channel(1, 0, Stage::Opened(0, vec![])).keytag()
    }

    /// The chain shows our channel, with `amount`, in the utxo `n#0`.
    fn on_chain(chain: &Chain, n: u8, amount: u64) {
        let channel = fixtures::channel(1, amount, Stage::Opened(0, vec![]));
        chain.set(BTreeMap::from([(
            fixtures::input(n, 0),
            fixtures::output(&channel),
        )]));
    }

    fn body(amount: u64, index: u64) -> SquashBody {
        SquashBody::new(amount, index, Indexes::default()).unwrap()
    }

    /// A squash of `body`, signed by the consumer.
    fn signed(body: SquashBody) -> Squash {
        let tag = keytag().split().1;
        let signature = fixtures::sk(fixtures::CONSUMER).sign(&tag.data(&body));
        Squash::new(body, signature)
    }

    #[tokio::test]
    async fn a_sync_overwrites_the_snapshot_with_the_chain() {
        let (mut session, chain, _) = session();

        on_chain(&chain, 7, 10_000_000);
        session.sync_l1().await.unwrap();
        let snapshot = session.cache().snapshot(&keytag()).unwrap().clone();
        assert_eq!(snapshot.adaptor.as_deref(), Some(URL));
        assert_eq!(snapshot.adaptor_key, fixtures::vk(fixtures::ADAPTOR));
        let l1 = snapshot.l1.unwrap();
        assert_eq!(
            (l1.stage.as_str(), l1.amount, l1.out_ref),
            ("Opened", 10_000_000, fixtures::input(7, 0))
        );

        // An add moved the channel to a new utxo: one snapshot still, overwritten.
        on_chain(&chain, 8, 12_000_000);
        session.sync_l1().await.unwrap();
        assert_eq!(session.cache().snapshots().count(), 1);
        let l1 = session.cache().snapshot(&keytag()).unwrap().l1.clone();
        let l1 = l1.unwrap();
        assert_eq!((l1.amount, l1.out_ref), (12_000_000, fixtures::input(8, 0)));
        assert_eq!(session.history().len(), 2, "both observed");

        // The same utxo again: nothing new to observe.
        session.sync_l1().await.unwrap();
        assert_eq!(session.history().len(), 2);

        // Gone from the chain: gone from the cache, and recorded, by the last utxo seen.
        chain.set(BTreeMap::new());
        session.sync_l1().await.unwrap();
        assert!(session.cache().snapshot(&keytag()).is_none());
        assert_eq!(
            session.history().entries().last().unwrap().event,
            Event::Gone {
                keytag: keytag(),
                txid: fixtures::input(8, 0).transaction_id()
            }
        );
    }

    #[tokio::test]
    async fn queueing_a_step_submits_nothing_and_checks_the_stage() {
        let (mut session, chain, _) = session();
        on_chain(&chain, 7, 10_000_000);
        session.sync_l1().await.unwrap();

        session.queue_step(&keytag(), Intent::Close).await.unwrap();
        assert_eq!(
            session.queued().steps,
            BTreeMap::from([(keytag(), Intent::Close)])
        );
        // Another step on the channel replaces it.
        session
            .queue_step(&keytag(), Intent::Add(1_000_000))
            .await
            .unwrap();
        assert_eq!(session.queued().steps[&keytag()], Intent::Add(1_000_000));
        assert!(
            !session
                .history()
                .entries()
                .iter()
                .any(|e| matches!(e.event, Event::Submitted { .. })),
            "nothing submitted"
        );

        // An opened channel can't elapse: refused, typed, with what it can do.
        let err = session
            .queue_step(&keytag(), Intent::Elapse)
            .await
            .unwrap_err();
        let Some(l1::StageError::Refused { stage, .. }) = err.downcast_ref() else {
            panic!("{err:#}");
        };
        assert_eq!(stage, "Opened");
        assert_eq!(session.queued().steps[&keytag()], Intent::Add(1_000_000));

        assert!(session.unqueue(&keytag()));
        assert!(session.queued().is_empty());
        assert!(!session.unqueue(&keytag()));
    }

    #[tokio::test]
    async fn an_in_flight_tx_settles_when_the_chain_shows_it() {
        let (session, chain, _) = session();
        let ours = fixtures::input(8, 0).transaction_id();
        let queued = Queued {
            in_flight: vec![InFlight {
                txid: ours,
                steps: BTreeMap::from([(keytag(), Intent::Add(2_000_000))]),
                opens: BTreeMap::new(),
            }],
            ..Default::default()
        };
        let mut session = session.with_queued(queued);

        // Still the utxo before ours: in flight, and the channel is busy.
        on_chain(&chain, 7, 10_000_000);
        session.sync_l1().await.unwrap();
        assert_eq!(session.queued().in_flight.len(), 1);
        assert!(session.queued().busy(&keytag()).is_some());

        // The utxo our tx made: landed.
        on_chain(&chain, 8, 12_000_000);
        session.sync_l1().await.unwrap();
        assert!(session.queued().in_flight.is_empty());

        // An end makes no utxo: gone from the chain is landed too.
        let mut session = session.with_queued(Queued {
            in_flight: vec![InFlight {
                txid: Hash::from([9; 32]),
                steps: BTreeMap::from([(keytag(), Intent::End)]),
                opens: BTreeMap::new(),
            }],
            ..Default::default()
        });
        chain.set(BTreeMap::new());
        session.sync_l1().await.unwrap();
        assert!(session.queued().in_flight.is_empty());
    }

    #[tokio::test]
    async fn an_in_flight_open_waits_until_the_chain_shows_it() {
        let (session, chain, _) = session();
        let ours = fixtures::input(8, 0).transaction_id();
        let mut session = session.with_queued(Queued {
            in_flight: vec![InFlight {
                txid: ours,
                steps: BTreeMap::new(),
                opens: BTreeMap::from([(
                    keytag(),
                    Open {
                        adaptor: URL.to_string(),
                        adaptor_key: fixtures::vk(fixtures::ADAPTOR),
                        close_period_ms: 0,
                        amount: 12_000_000,
                    },
                )]),
            }],
            ..Default::default()
        });

        // Not on chain yet: still in flight, not taken as gone.
        chain.set(BTreeMap::new());
        session.sync_l1().await.unwrap();
        assert_eq!(session.queued().in_flight.len(), 1);

        on_chain(&chain, 8, 12_000_000);
        session.sync_l1().await.unwrap();
        assert!(session.queued().in_flight.is_empty());
    }

    #[tokio::test]
    async fn nothing_queued_is_nothing_to_pick() {
        let (session, _, _) = session();
        let err = session.pick_queued().await.err().unwrap();
        assert_eq!(err.to_string(), "nothing is queued");
    }

    #[tokio::test]
    async fn submitted_and_observed_are_linked_by_txid() {
        let (session, chain, _) = session();
        let ours = fixtures::input(7, 0).transaction_id();
        // We submitted the tx that makes utxo `7#0`.
        let mut history = History::default();
        history.push(
            Duration::from_millis(1),
            Event::Submitted {
                kind: TxKind::Open,
                keytags: vec![keytag()],
                txid: ours,
            },
        );
        let mut session = session.with_history(history);

        on_chain(&chain, 7, 10_000_000);
        session.sync_l1().await.unwrap();
        // Someone else moved it on: an observation no submission of ours matches.
        on_chain(&chain, 8, 9_000_000);
        session.sync_l1().await.unwrap();

        let observed: Vec<(Hash<32>, StageKind, u64)> = session
            .history()
            .entries()
            .iter()
            .filter_map(|e| match &e.event {
                Event::Observed {
                    keytag: k,
                    stage,
                    amount,
                    txid,
                } if *k == keytag() => Some((*txid, *stage, *amount)),
                _ => None,
            })
            .collect();
        assert_eq!(
            observed,
            [
                (ours, StageKind::Opened, 10_000_000),
                (
                    fixtures::input(8, 0).transaction_id(),
                    StageKind::Opened,
                    9_000_000
                )
            ]
        );
        let submitted: Vec<Hash<32>> = session
            .history()
            .entries()
            .iter()
            .filter_map(|e| match &e.event {
                Event::Submitted { keytags, txid, .. } if keytags.contains(&keytag()) => {
                    Some(*txid)
                }
                _ => None,
            })
            .collect();
        assert!(submitted.contains(&observed[0].0), "ours landed");
        assert!(!submitted.contains(&observed[1].0), "someone else's");

        // Drained: handed over, none kept, numbering carries on.
        let drained = session.drain_history();
        assert_eq!(drained.iter().map(|e| e.seq).collect::<Vec<_>>(), [0, 1, 2]);
        assert!(session.history().is_empty());
        session.give_up(ours);
        assert_eq!(session.history().entries()[0].seq, 3);
    }

    #[tokio::test]
    async fn a_squash_overwrites_the_snapshot_with_the_adaptor() {
        let (mut session, chain, fake) = session();
        on_chain(&chain, 7, 10_000_000);
        session.sync_l1().await.unwrap();
        assert_eq!(session.cache().snapshot(&keytag()).unwrap().l2, None);

        // The adaptor proposes a squash (nothing more owed, a new index), then is content.
        fake.squashes.lock().unwrap().extend([
            squash::Response::Incomplete(SquashProposal {
                proposal: body(5, 3),
                current: signed(body(5, 2)),
                unlockeds: vec![],
                lockeds: vec![],
            }),
            squash::Response::Complete,
        ]);
        session.sync(&keytag()).await.unwrap();
        assert!(fake.squashes.lock().unwrap().is_empty(), "both answered");

        let snapshot = session.cache().snapshot(&keytag()).unwrap().clone();
        let l2 = snapshot.l2.clone().unwrap();
        assert_eq!((&l2.squash, l2.held), (&body(5, 3), 0));
        assert_eq!(snapshot.spendable(), Some(10_000_000 - 5));

        // A later scan of the chain keeps what the adaptor showed.
        on_chain(&chain, 8, 12_000_000);
        session.sync_l1().await.unwrap();
        let snapshot = session.cache().snapshot(&keytag()).unwrap();
        assert_eq!(snapshot.l2, Some(l2));
        assert_eq!(snapshot.spendable(), Some(12_000_000 - 5));
    }

    #[tokio::test]
    async fn observing_l2_signs_nothing_and_records_the_squash_held() {
        let (mut session, chain, fake) = session();
        on_chain(&chain, 7, 10_000_000);
        session.sync_l1().await.unwrap();

        // A proposal is pending: observed, not signed. Only the one status is asked for.
        fake.squashes.lock().unwrap().extend([
            squash::Response::Incomplete(SquashProposal {
                proposal: body(9, 3),
                current: signed(body(5, 2)),
                unlockeds: vec![],
                lockeds: vec![],
            }),
            squash::Response::Complete,
        ]);
        let standing = session.observe_l2(&keytag()).await.unwrap().unwrap();
        assert_eq!((standing.squash, standing.held), (body(5, 2), 0));
        assert_eq!(fake.squashes.lock().unwrap().len(), 1, "nothing posted");
        let snapshot = session.cache().snapshot(&keytag()).unwrap();
        assert_eq!(snapshot.spendable(), Some(10_000_000 - 5));
        assert!(session.history().entries().iter().all(|e| e.event.is_l1()));
    }

    #[tokio::test]
    async fn commits_are_recorded_taken_resolved_or_refused() {
        let (mut session, chain, fake) = session();
        on_chain(&chain, 7, 10_000_000);
        session.sync_l1().await.unwrap();
        session.drain_history();

        let secret = konduit_core::Secret([9; 32]);
        let paid = Lock::from(secret);
        let refused = Lock([8; 32]);
        fake.commits.lock().unwrap().extend([
            Ok(commit::Response::Success(secret)),
            Err(konduit_l2_dto::Error {
                slug: "unroutable".into(),
                status: 422,
                detail: "no route".into(),
            }),
        ]);
        let quote = |index| quote::Response {
            index,
            amount: 1_000,
            relative_timeout: 60_000,
            fee: 7,
        };

        session
            .commit(&keytag(), "konduit", paid, &quote(1), vec![])
            .await
            .unwrap();
        let e = session
            .commit(&keytag(), "konduit", refused, &quote(2), vec![])
            .await
            .unwrap_err();
        let Some(AdaptorError::Refused(error)) = AdaptorError::of(&e) else {
            panic!("{e:#}")
        };
        assert_eq!(error.slug, "unroutable");

        let events: Vec<Event> = session
            .drain_history()
            .into_iter()
            .map(|e| e.event)
            .collect();
        assert_eq!(
            events,
            [
                Event::Committed {
                    keytag: keytag(),
                    rail: "konduit".into(),
                    lock: paid,
                    index: 1,
                    amount: 1_000,
                    fee: 7,
                },
                Event::Resolved {
                    keytag: keytag(),
                    lock: paid,
                    via: Via::Commit,
                },
                Event::Failed {
                    keytag: keytag(),
                    lock: refused,
                    slug: "unroutable".into(),
                },
            ]
        );
    }

    /// What an adaptor answers once it holds our null squash, and nothing more.
    fn null_held() -> squash::Response {
        squash::Response::Incomplete(SquashProposal {
            proposal: SquashBody::default(),
            current: signed(SquashBody::default()),
            unlockeds: vec![],
            lockeds: vec![],
        })
    }

    /// A quote is never preceded by a squash: an adaptor holding none from us refuses it, and
    /// the refusal says a squash is required. The null squash is sent only when asked for.
    #[tokio::test]
    async fn a_quote_needs_a_squash_sent_by_hand() {
        let (mut session, chain, fake) = session();
        on_chain(&chain, 7, 10_000_000);
        session.sync_l1().await.unwrap();
        session.drain_history();

        fake.quotes.lock().unwrap().push_back(Err(
            "data: channel : no receipt: submit a null squash first",
        ));
        let e = session
            .quote(&keytag(), "konduit", 993, vec![])
            .await
            .unwrap_err();
        assert!(l2::is_no_receipt(&e), "{e:#}");
        assert!(session.drain_history().is_empty());

        // Sent: accepted, as a squash at 0, 0, and logged so.
        fake.squashes.lock().unwrap().push_back(null_held());
        let (_, outcome) = session.null_squash(&keytag()).await.unwrap();
        assert_eq!(
            outcome,
            l2::SquashOutcome::Squashed {
                index: 0,
                amount: 0,
                locks: vec![],
            }
        );
        let events: Vec<Event> = session
            .drain_history()
            .into_iter()
            .map(|e| e.event)
            .collect();
        assert_eq!(
            events,
            [Event::Squashed {
                keytag: keytag(),
                index: 0,
                amount: 0,
                resolved: 0,
            }]
        );
    }
}
