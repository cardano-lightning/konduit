//! A consumer's session: the stateful instance over what it keeps.
//!
//! Fat context, thin methods. The session holds everything an operation needs (the named
//! adaptors, the cache, the stubs, the keys, the chain connector, the live adaptor
//! clients), so each method is little more than "look up the right client, check, act,
//! record". [`l1::Client`] and [`l2::Client`] stay stateless and usable on their own.
//!
//! - Kept: the [`Stubs`] are the one that matters: each change is handed to `save`
//!   *before* it is applied, so a platform can append it durably, and if that fails the
//!   operation fails. The [`Cache`], [`History`] and the queue ([`Saved`]) are plain data,
//!   saved by the caller whenever it likes.
//! - An adaptor is a name and a url. A channel's adaptor is the named adaptor whose `/info`
//!   has the channel's key; two names with one key is an error ([`NoAdaptor::Several`]).
//! - Channels are addressed by [`Keytag`] (our key and the channel's tag), so one session
//!   serves several keys. Which keys are ours is the [`Keyring`]; its keys and the wallet's
//!   are never recorded.

use crate::{
    Adaptor,
    adaptor::Error as AdaptorError,
    cache::{Cache, Info, L1Snapshot, L2Snapshot, Snapshot},
    core::{Address, Duration, Hash, Keytag, Lock, SquashBody, address::kind},
    history::{Event, History, StageKind, TxKind, Via},
    keyring::Keyring,
    l1::{self, Intent, OpenIntent},
    l2,
    signer::Signer,
    stubs::{Save, Stub, StubChange, Stubs},
    view::{self, ChannelRef, Entry, Kept, Preview, QueueView, Sent, Step, Submitted, Unqueued},
};
use anyhow::{Result, anyhow, bail};
use cardano_connector::CardanoConnector;
use cardano_wallet::Wallet;
use http_client::{Transport, codec};
use konduit_core::VerifyingKey;
use konduit_l2_dto::{commit, info, quote, squash};
use konduit_tx2::{Queue, Ref, Saved, queue::Batch};
use std::collections::{BTreeMap, BTreeSet};

/// How to reach an adaptor, given its url.
type Http<T> = Box<dyn Fn(&str) -> http_client::Client<T, codec::Json>>;

/// What's queued, picked into a tx ([`Session::pick_queued`]): not yet built or signed.
pub struct Picked {
    queue: Queue,
    pub preview: Preview,
}

/// What [`Session::unqueue`] drops.
pub enum Unqueue {
    /// What's staged for one channel.
    Channel(Keytag),
    /// A sent tx, forgotten: its channels may be picked again.
    Tx(Hash<32>),
    /// Everything staged, and every sent tx forgotten.
    All,
}

/// Why no one adaptor serves a channel.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NoAdaptor {
    #[error("channel {keytag} is not known: the chain hasn't shown it")]
    Unknown { keytag: Keytag },
    #[error(
        "channel {keytag} is with adaptor key {key}, which no named adaptor has{}",
        if unreachable.is_empty() { String::new() } else { format!(" (unreachable: {})", unreachable.join(", ")) }
    )]
    Missing {
        keytag: Keytag,
        key: VerifyingKey,
        unreachable: Vec<String>,
    },
    #[error("channel {keytag} is with adaptor key {key}, which several named adaptors have ({}): name each adaptor once", names.join(", "))]
    Several {
        keytag: Keytag,
        key: VerifyingKey,
        names: Vec<String>,
    },
}

/// Urls are compared without a trailing slash, so `http://a/` and `http://a` are one adaptor.
pub fn normalize(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

pub struct Session<C: CardanoConnector, T: Transport, W: Wallet> {
    /// The named adaptors: name → url (normalised).
    named: BTreeMap<String, String>,
    cache: Cache,
    history: History,
    /// The L1 queue: what's staged and sent. The user's intent: saved by the caller, not
    /// rebuilt from the chain.
    saved: Saved,
    /// The stubs of the cheques we've signed, each change handed to `save` before it's applied.
    stubs: Stubs,
    save: Save,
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
    /// Live clients, by url, for adaptors we've talked to this run.
    live: Vec<(String, Adaptor<T>)>,
    l1_tuning: l1::Tuning,
}

impl<C, T, W> Session<C, T, W>
where
    C: CardanoConnector,
    T: Transport,
    T::Error: Into<anyhow::Error>,
    W: Wallet,
{
    /// `named`: the adaptors, name → url. `stubs`: the stubs, and where each change to them is
    /// saved before it is applied.
    pub fn new(
        named: BTreeMap<String, String>,
        cache: Cache,
        (stubs, save): (Stubs, impl FnMut(&StubChange) -> Result<()> + 'static),
        keyring: Keyring,
        wallet: W,
        connector: C,
        http: impl Fn(&str) -> http_client::Client<T, codec::Json> + 'static,
    ) -> Self {
        Self {
            named: named.into_iter().map(|(n, u)| (n, normalize(&u))).collect(),
            cache,
            history: History::default(),
            saved: Saved::default(),
            stubs,
            save: Box::new(save),
            keyring,
            wallet,
            connector,
            http: Box::new(http),
            host_address: None,
            live: Vec::new(),
            l1_tuning: l1::Tuning::default(),
        }
    }

    /// How L1 txs are made. Default: [`l1::Tuning::default`].
    pub fn set_l1_tuning(&mut self, tuning: l1::Tuning) {
        self.l1_tuning = tuning;
    }

    /// Where the konduit validator is deployed. If never said, an adaptor's `/info` is asked.
    pub fn set_host_address(&mut self, host_address: Address<kind::Shelley>) {
        self.host_address = Some(host_address);
    }

    /// The activity logs to add to. Default: an empty [`History`].
    pub fn with_history(mut self, history: History) -> Self {
        self.history = history;
        self
    }

    /// The L1 queue, as last saved. Default: nothing.
    pub fn with_saved(mut self, saved: Saved) -> Self {
        self.saved = saved;
        self
    }

    pub fn saved(&self) -> &Saved {
        &self.saved
    }

    pub fn keyring(&self) -> &Keyring {
        &self.keyring
    }

    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    pub fn history(&self) -> &History {
        &self.history
    }

    /// Drops history entries older than `before`; returns how many went.
    pub fn prune_history(&mut self, before: Duration) -> usize {
        self.history.prune(before)
    }

    /// Records the cheques the stubs have dropped without our seeing them resolved.
    fn note_timeouts(&mut self) {
        let stubs = &self.stubs;
        self.history
            .time_out(l2::now(), |lock| stubs.get(lock).is_some());
    }

    fn url(&self, name: &str) -> Result<String> {
        self.named
            .get(name)
            .cloned()
            .ok_or_else(|| anyhow!("no adaptor `{name}`"))
    }

    /// Asks the named adaptor who it is and on what terms, and remembers the answer.
    pub async fn sync_info(&mut self, name: &str) -> Result<info::Response> {
        let url = self.url(name)?;
        let adaptor = Adaptor::new((self.http)(&url), None).await?;
        let info = adaptor.info().clone();
        self.cache.insert_info(
            &url,
            Info {
                fetched_at: l2::now(),
                response: info.clone(),
            },
        );
        self.live.retain(|(u, _)| *u != url);
        self.live.push((url, adaptor));
        Ok(info)
    }

    /// The named adaptors whose cached info has `key`.
    fn named_with_key(&self, key: &VerifyingKey) -> Vec<String> {
        self.named
            .iter()
            .filter(|(_, url)| {
                self.cache
                    .info(url)
                    .is_some_and(|i| i.adaptor_key() == *key)
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// The name of the adaptor serving `keytag`, by what's cached.
    pub fn adaptor_of(&self, keytag: &Keytag) -> std::result::Result<String, NoAdaptor> {
        let key = self
            .cache
            .snapshot(keytag)
            .ok_or_else(|| NoAdaptor::Unknown {
                keytag: keytag.clone(),
            })?
            .adaptor_key;
        let mut names = self.named_with_key(&key);
        match names.len() {
            1 => Ok(names.remove(0)),
            0 => Err(NoAdaptor::Missing {
                keytag: keytag.clone(),
                key,
                unreachable: vec![],
            }),
            _ => Err(NoAdaptor::Several {
                keytag: keytag.clone(),
                key,
                names,
            }),
        }
    }

    /// Asks every named adaptor not heard from yet who it is; returns those that didn't answer.
    async fn sync_unheard(&mut self) -> Vec<String> {
        let mut unreachable = Vec::new();
        for (name, url) in self.named.clone() {
            if self.cache.info(&url).is_none() && self.sync_info(&name).await.is_err() {
                unreachable.push(name);
            }
        }
        unreachable
    }

    // ---- l1 -------------------------------------------------------------

    fn l1(&self) -> l1::Client<'_, C> {
        l1::Client::with_tuning(&self.connector, self.l1_tuning.clone())
    }

    /// Scans the chain for our channels (those of any key on the keyring), overwriting their
    /// snapshots, and asks every named adaptor not heard from yet who it is (so each channel's
    /// adaptor can be told by its key). One that can't be reached is left for `status` to tell.
    pub async fn sync_l1(&mut self) -> Result<()> {
        if self.keyring.is_empty() {
            bail!("the keyring is empty, so no channel is ours to look for");
        }
        self.sync_unheard().await;

        let keyring = &self.keyring;
        let channels: Vec<_> = self
            .l1()
            .channels(|key| keyring.has(key), None)
            .await?
            .collect();

        let now = l2::now();
        let mut seen = BTreeSet::new();
        for (out_ref, channel) in channels {
            let keytag = channel.keytag();
            let adaptor_key = channel.constants().sub_vkey;
            let amount = channel.amount();

            let prior = self.cache.snapshot(&keytag).cloned();
            if prior.as_ref().is_none_or(|p| p.l1.out_ref != out_ref) {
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
                    l1: L1Snapshot {
                        stage: channel.stage().clone(),
                        amount,
                        out_ref,
                        seen_at: now,
                    },
                    l2,
                },
            );
            seen.insert(keytag);
        }

        // What the chain no longer shows is no longer a channel.
        let gone: Vec<(Keytag, Hash<32>)> = self
            .cache
            .snapshots()
            .filter(|(k, _)| !seen.contains(*k))
            .map(|(k, s)| (k.clone(), s.l1.out_ref.transaction_id()))
            .collect();
        for (keytag, txid) in gone {
            self.cache.remove_snapshot(&keytag);
            log(&mut self.history, Event::Gone { keytag, txid });
        }

        Ok(())
    }

    /// Where the validator is deployed: as said, else as the adaptor at `url` (or any we've
    /// heard from) says.
    fn host_address_for(&self, url: Option<&str>) -> Result<Address<kind::Shelley>> {
        if let Some(address) = &self.host_address {
            return Ok(address.clone());
        }
        let cached = url
            .and_then(|url| self.cache.info(url))
            .or_else(|| self.cache.infos().next().map(|(_, c)| c))
            .ok_or_else(|| anyhow!("no host address: where is the validator deployed? sync an adaptor's info, or give it"))?;
        Address::try_from(cached.response.tx_help.host_address.as_str())
    }

    /// The url of the adaptor serving `keytag`, by what's cached.
    fn url_of(&self, keytag: &Keytag) -> Option<String> {
        let name = self.adaptor_of(keytag).ok()?;
        self.named.get(&name).cloned()
    }

    // ---- l1 queue ---------------------------------------------------------

    /// The L1 queue over the chain as it is now: what was saved, restored, and what has landed
    /// settled. The validator is looked for at the host address, or `url`'s if none is set.
    async fn queue(&mut self, url: Option<&str>) -> Result<Queue> {
        let host_address = self.host_address_for(url)?;
        let mut queue = self.l1().queue(&self.wallet, None, &host_address).await?;
        let keyring = &self.keyring;
        queue.keep_if(|channel| {
            let constants = channel.constants();
            keyring.has(&constants.add_vkey) || keyring.has(&constants.sub_vkey)
        });
        queue.restore(self.saved.clone());
        queue.settle();
        self.saved = queue.save();
        Ok(queue)
    }

    /// The adaptor's name for a channel: by what's cached, else by `key`, its adaptor's key
    /// (a channel not yet on chain).
    fn adaptor_label(&self, keytag: &Keytag, key: Option<VerifyingKey>) -> String {
        let key = match (self.adaptor_of(keytag), key) {
            (Ok(name), _) => return name,
            (Err(NoAdaptor::Missing { key, .. }), _) => key,
            (Err(NoAdaptor::Several { .. }), _) => return "ambiguous".to_string(),
            (Err(NoAdaptor::Unknown { .. }), Some(key)) => key,
            (Err(NoAdaptor::Unknown { .. }), None) => return "?".to_string(),
        };
        match self.named_with_key(&key).as_slice() {
            [one] => one.clone(),
            [] => format!("unknown {}", &key.to_string()[..8]),
            _ => "ambiguous".to_string(),
        }
    }

    /// The channel `keytag`, as a person names it.
    pub fn channel_ref(&self, keytag: &Keytag) -> ChannelRef {
        self.channel_ref_with(keytag, None)
    }

    fn channel_ref_with(&self, keytag: &Keytag, adaptor_key: Option<VerifyingKey>) -> ChannelRef {
        let (key, tag) = keytag.split();
        ChannelRef {
            keytag: keytag.clone(),
            tag: view::tag_label(&tag),
            key: self.keyring.name(&key).unwrap_or("?").to_string(),
            adaptor: self.adaptor_label(keytag, adaptor_key),
        }
    }

    /// A batch's steps and opens, as entries.
    fn entries(&self, batch: &Batch) -> Vec<Entry> {
        let steps = batch.wants().iter().filter_map(|(r, want)| match r {
            Ref::ByKeytag(keytag) => Some(Entry {
                channel: self.channel_ref(keytag),
                step: Step::Want(want.clone()),
            }),
            Ref::ByInput(_) => None,
        });
        let opens = batch.opens().iter().map(|(keytag, channel)| Entry {
            channel: self.channel_ref_with(keytag, Some(channel.constants().sub_vkey)),
            step: Step::Open {
                amount: channel.amount(),
            },
        });
        steps.chain(opens).collect()
    }

    /// What's saved: staged, and sent but not seen landing (as of the last look at the chain).
    pub fn queue_view(&self) -> QueueView {
        QueueView {
            queued: self.entries(&self.saved.staged),
            in_flight: self
                .saved
                .in_flight
                .iter()
                .map(|(txid, batch)| Sent {
                    txid: txid.to_string(),
                    carried: self.entries(batch),
                })
                .collect(),
        }
    }

    /// As [`Self::queue_view`], after settling what the chain now shows landed.
    pub async fn sync_queue(&mut self) -> Result<QueueView> {
        let url = self.saved.staged.keytags().find_map(|k| self.url_of(&k));
        self.queue(url.as_deref()).await?;
        Ok(self.queue_view())
    }

    /// Queues opening the channel `keytag` (so, with its key) with the named adaptor, on the
    /// terms it states now: asked afresh, and kept with the open. Signs and submits nothing.
    pub async fn queue_open(&mut self, name: &str, keytag: &Keytag, amount: u64) -> Result<Entry> {
        if self.cache.snapshot(keytag).is_some() {
            bail!("channel {keytag} is already on chain");
        }
        let info = self.sync_info(name).await?;
        let url = self.url(name)?;
        let params = &info.channel_parameters;
        let (key, tag) = keytag.split();
        let open = OpenIntent {
            tag,
            sub_vkey: params.adaptor_key,
            close_period: params.close_period,
            amount,
        };
        let mut queue = self.queue(Some(&url)).await?;
        if queue.opens().contains_key(keytag) {
            bail!("channel {keytag} is already queued to open");
        }
        l1::stage(&mut queue, &key, vec![open], &BTreeMap::new())?;
        self.saved = queue.save();
        Ok(Entry {
            channel: self.channel_ref_with(keytag, Some(params.adaptor_key)),
            step: Step::Open { amount },
        })
    }

    /// Queues `intent` on our channel `keytag`, if the chain shows a stage that can take it
    /// (a time bound waits for the pick). Replaces a step queued for it before. Signs and
    /// submits nothing.
    pub async fn queue_step(&mut self, keytag: &Keytag, intent: Intent) -> Result<Entry> {
        let (key, tag) = keytag.split();
        let mut queue = self.queue(self.url_of(keytag).as_deref()).await?;
        l1::stage(&mut queue, &key, vec![], &BTreeMap::from([(tag, intent)]))?;
        self.saved = queue.save();
        Ok(Entry {
            channel: self.channel_ref(keytag),
            step: Step::Want(intent.want()),
        })
    }

    /// Drops from the queue, as `which` says; what went. Reads no chain.
    pub fn unqueue(&mut self, which: Unqueue) -> Result<Unqueued> {
        let mut out = Unqueued::default();
        let saved = &mut self.saved;
        match which {
            Unqueue::All => {
                let all = std::mem::take(saved);
                out.dropped = self.entries(&all.staged);
                out.forgot = all.in_flight.keys().map(|t| t.to_string()).collect();
            }
            Unqueue::Tx(txid) => {
                if saved.in_flight.remove(&txid).is_none() {
                    bail!("no tx {txid} is in flight");
                }
                out.forgot.push(txid.to_string());
            }
            Unqueue::Channel(keytag) => {
                let only = saved.staged.take_channel(&keytag);
                if only.is_empty() {
                    bail!("nothing queued for channel {keytag}");
                }
                out.dropped = self.entries(&only);
            }
        }
        Ok(out)
    }

    /// Picks what's queued into a tx, as of now: what goes in, and what stays queued and why.
    /// Fails if nothing can go in. Build, sign and submit it with [`Session::submit_queued`].
    pub async fn pick_queued(&mut self) -> Result<Picked> {
        if self.saved.staged.is_empty() {
            bail!("nothing is queued");
        }
        let url = self.saved.staged.keytags().find_map(|k| self.url_of(&k));
        let mut queue = self.queue(url.as_deref()).await?;
        let interval = l1::window(self.l1_tuning.window);
        let picked = queue.pick(interval.clone());
        let blocked: BTreeMap<Ref, String> = queue
            .blocked(&interval)
            .into_iter()
            .map(|(r, why)| (r, why.to_string()))
            .collect();
        // `save` folds the picked batch back into staged: leave it out, it goes in the tx.
        let picked_keytags: BTreeSet<Keytag> = queue.picked().keytags().collect();
        let kept: Vec<Kept> = self
            .entries(&queue.save().staged)
            .into_iter()
            .filter(|entry| !picked_keytags.contains(&entry.channel.keytag))
            .map(|entry| {
                let why = blocked
                    .get(&Ref::ByKeytag(entry.channel.keytag.clone()))
                    .cloned()
                    .unwrap_or_else(|| "no room in this tx".to_string());
                Kept { entry, why }
            })
            .collect();
        match picked {
            Ok(()) => {}
            Err(konduit_tx2::queue::BuildError::Empty) => {
                let why: Vec<String> = kept
                    .iter()
                    .map(|k| format!("{}: {}", k.entry.channel.tag, k.why))
                    .collect();
                bail!("nothing queued can go in a tx now: {}", why.join("; "));
            }
            Err(e) => return Err(e.into()),
        }
        let send = self.entries(queue.picked());
        Ok(Picked {
            queue,
            preview: Preview { send, kept },
        })
    }

    /// Builds what `picked` holds, signs it (wallet, and every keyring key it needs) and
    /// submits it. It stays in flight until a look at the chain shows it landed.
    pub async fn submit_queued(&mut self, picked: Picked) -> Result<Submitted> {
        let Picked { mut queue, preview } = picked;
        let keytags: Vec<Keytag> = queue.picked().keytags().collect();
        let signers = queue.picked_signers();
        let (mut tx, wallet_vk) = self.l1().build(&mut queue, &self.wallet).await?;
        for signer in signers.into_iter().filter(|s| s != &wallet_vk) {
            let key = VerifyingKey::from(signer);
            let signature = self.keyring.sign(&key, tx.id().as_ref()).await?;
            tx.add_witness(signer, cardano_sdk::Signature::from(signature));
        }
        let txid = self.wallet.submit(&tx).await?;
        // Built: in flight in the queue, whether or not the node took it.
        self.saved = queue.save();
        log(
            &mut self.history,
            Event::Submitted {
                kind: TxKind::Staged,
                keytags,
                txid,
            },
        );
        Ok(Submitted {
            txid: txid.to_string(),
            carried: preview.send,
            kept: preview.kept,
        })
    }

    // ---- l2 -------------------------------------------------------------

    /// The name of the adaptor serving `keytag`, connected. If what's cached doesn't tell one
    /// adaptor, the named adaptors not heard from yet are asked first.
    pub async fn serving(&mut self, keytag: &Keytag) -> Result<String> {
        let name = match self.adaptor_of(keytag) {
            Err(NoAdaptor::Missing { .. }) => {
                let unreachable = self.sync_unheard().await;
                self.adaptor_of(keytag).map_err(|e| match e {
                    NoAdaptor::Missing { keytag, key, .. } => NoAdaptor::Missing {
                        keytag,
                        key,
                        unreachable,
                    },
                    e => e,
                })?
            }
            other => other?,
        };
        let url = self.url(&name)?;
        if !self.live.iter().any(|(u, _)| *u == url) {
            self.sync_info(&name).await?;
        }
        Ok(name)
    }

    /// The url of the adaptor serving `keytag`, connected.
    async fn connected(&mut self, keytag: &Keytag) -> Result<String> {
        let name = self.serving(keytag).await?;
        self.url(&name)
    }

    /// Whether the latest squash cached for `keytag` covers `index`.
    pub fn is_squashed(&self, keytag: &Keytag, index: u64) -> bool {
        self.cache
            .snapshot(keytag)
            .and_then(|s| s.l2.as_ref())
            .is_some_and(|l2| l2.squash.is_index_squashed(index))
    }

    /// The live stub that rules out paying `lock` on `keytag`, checked before quoting: one on
    /// another channel, or one its channel's latest cached squash covers. A stub on `keytag`
    /// not yet squashed doesn't: re-signing the same (keytag, index) is a retry, and the
    /// commit's [`Stubs::admit`] still refuses another index.
    pub fn lock_used(&self, keytag: &Keytag, lock: &Lock) -> Option<Stub> {
        self.stubs
            .live_stub(lock, l2::now())
            .filter(|stub| stub.keytag != *keytag || self.is_squashed(&stub.keytag, stub.index))
    }

    pub async fn quote(
        &mut self,
        keytag: &Keytag,
        rail: &str,
        amount: u64,
        instruction: Vec<u8>,
    ) -> Result<quote::Response> {
        let url = self.connected(keytag).await?;
        let signer = self.keyring.signer(&keytag.split().0)?;
        let quoted = l2_for(&mut self.live, &signer, &url, keytag)?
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
        let url = self.connected(keytag).await?;
        let signer = self.keyring.signer(&keytag.split().0)?;
        let outcome = l2_for(&mut self.live, &signer, &url, keytag)?
            .commit(
                &mut self.stubs,
                &mut self.save,
                rail,
                lock,
                quote,
                instruction,
            )
            .await;
        // The commit ran the stubs' gc, whatever came of it.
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

    /// Where the inbound leg stands: what the adaptor expects signed next, and the unlocked
    /// cheques a pending payment has resolved into. Signs nothing; what it shows held is
    /// recorded in the snapshot.
    pub async fn squash_status(&mut self, keytag: &Keytag) -> Result<squash::Response> {
        let url = self.connected(keytag).await?;
        let signer = self.keyring.signer(&keytag.split().0)?;
        let status = l2_for(&mut self.live, &signer, &url, keytag)?
            .squash_status()
            .await?;
        if let Some(standing) = l2::Standing::from_status(&status) {
            self.record_l2(keytag, &standing);
        }
        Ok(status)
    }

    /// Squashes: asks where the channel stands (or, `null_first`, sends the null squash, which
    /// an adaptor needs before it takes a quote, and changes nothing once it holds a later
    /// one), then signs what the adaptor proposes if `confirm` says so, accepting only unlocked
    /// cheques the stubs show we signed. What was signed: the squash and the cheques it took
    /// in (a first null squash is `Squashed` at 0, 0), or nothing.
    pub async fn squash(
        &mut self,
        keytag: &Keytag,
        null_first: bool,
        confirm: impl FnOnce(&squash::Response) -> Result<bool>,
    ) -> Result<l2::SquashOutcome> {
        let (status, null) = if null_first {
            let known = self.cache.snapshot(keytag).is_some_and(|s| s.l2.is_some());
            let url = self.connected(keytag).await?;
            let signer = self.keyring.signer(&keytag.split().0)?;
            let status = l2_for(&mut self.live, &signer, &url, keytag)?
                .squash(SquashBody::default())
                .await?;
            let first = !known && l2::holds_null_squash(&status);
            if first {
                log(
                    &mut self.history,
                    Event::Squashed {
                        keytag: keytag.clone(),
                        index: 0,
                        amount: 0,
                        resolved: 0,
                    },
                );
            }
            let null = match first {
                true => l2::SquashOutcome::Squashed {
                    index: 0,
                    amount: 0,
                    locks: vec![],
                },
                false => l2::SquashOutcome::Unchanged,
            };
            (status, null)
        } else {
            (
                self.squash_status(keytag).await?,
                l2::SquashOutcome::Unchanged,
            )
        };
        let and_confirm = confirm(&status)?;

        let now = l2::now();
        self.stubs.commit(StubChange::Gc { now }, &mut self.save)?;
        self.note_timeouts();
        let url = self.connected(keytag).await?;
        let signer = self.keyring.signer(&keytag.split().0)?;
        let l2::Synced {
            squashed,
            signed,
            standing,
        } = l2_for(&mut self.live, &signer, &url, keytag)?
            .sync_tracked(status, and_confirm, &self.stubs)
            .await?;
        if let Some(standing) = &standing {
            self.record_l2(keytag, standing);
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
            _ => null,
        })
    }

    fn record_l2(&mut self, keytag: &Keytag, standing: &l2::Standing) {
        if let Some(snapshot) = self.cache.snapshot_mut(keytag) {
            snapshot.l2 = Some(L2Snapshot {
                squash: standing.squash.clone(),
                held: standing.held,
                seen_at: l2::now(),
            });
        }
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
    use konduit_tx2::{fixtures, step::Want};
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
            payment: &cardano_sdk::Credential,
            delegation: Option<&cardano_sdk::Credential>,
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
            BTreeMap::from([("a".to_string(), URL.to_string())]),
            Cache::default(),
            (Stubs::default(), |_: &StubChange| Ok(())),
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
    async fn a_lock_is_used_by_another_channel_or_a_squashed_stub() {
        let (mut session, chain, _) = session();
        on_chain(&chain, 7, 10_000_000);
        session.sync_l1().await.unwrap();
        let lock = Lock([7; 32]);
        let other = Keytag::new(&keytag().split().0, &konduit_core::Tag::from(b"x".to_vec()));
        let stub = Stub {
            keytag: keytag(),
            index: 1,
            timeout: l2::now().saturating_add(Duration::from_secs(3600)),
        };
        assert_eq!(session.lock_used(&keytag(), &lock), None, "new");
        session.stubs.record(lock, stub.clone());

        assert_eq!(
            session.lock_used(&keytag(), &lock),
            None,
            "not squashed: a retry"
        );
        assert_eq!(
            session.lock_used(&other, &lock),
            Some(stub.clone()),
            "other channel"
        );
        session.record_l2(
            &keytag(),
            &l2::Standing {
                squash: body(0, 1),
                held: 0,
            },
        );
        assert!(session.is_squashed(&keytag(), 1));
        assert_eq!(
            session.lock_used(&keytag(), &lock),
            Some(stub),
            "squashed: paid"
        );
    }

    #[tokio::test]
    async fn a_sync_overwrites_the_snapshot_with_the_chain() {
        let (mut session, chain, _) = session();

        on_chain(&chain, 7, 10_000_000);
        session.sync_l1().await.unwrap();
        let snapshot = session.cache().snapshot(&keytag()).unwrap().clone();
        assert_eq!(session.adaptor_of(&keytag()).unwrap(), "a");
        assert_eq!(snapshot.adaptor_key, fixtures::vk(fixtures::ADAPTOR));
        let l1 = snapshot.l1;
        assert_eq!(
            (l1.stage.label(), l1.amount, l1.out_ref),
            ("Opened", 10_000_000, fixtures::input(7, 0))
        );

        // An add moved the channel to a new utxo: one snapshot still, overwritten.
        on_chain(&chain, 8, 12_000_000);
        session.sync_l1().await.unwrap();
        assert_eq!(session.cache().snapshots().count(), 1);
        let l1 = session.cache().snapshot(&keytag()).unwrap().l1.clone();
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
        let staged = |s: &Test| {
            s.saved()
                .staged
                .wants()
                .values()
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(staged(&session), [Want::Close]);
        // Another step on the channel replaces it.
        session
            .queue_step(&keytag(), Intent::Add(1_000_000))
            .await
            .unwrap();
        assert_eq!(staged(&session), [Want::Add { amount: 1_000_000 }]);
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
        assert_eq!(staged(&session), [Want::Add { amount: 1_000_000 }]);

        let gone = session.unqueue(Unqueue::Channel(keytag())).unwrap();
        assert_eq!(gone.dropped.len(), 1);
        assert!(session.saved().staged.is_empty());
        assert!(session.unqueue(Unqueue::Channel(keytag())).is_err());
    }

    #[tokio::test]
    async fn nothing_queued_is_nothing_to_pick() {
        let (mut session, _, _) = session();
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
        let drained = session.history.drain();
        assert_eq!(drained.iter().map(|e| e.seq).collect::<Vec<_>>(), [0, 1, 2]);
        assert!(session.history().is_empty());
        on_chain(&chain, 9, 9_000_000);
        session.sync_l1().await.unwrap();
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
        session.squash(&keytag(), true, |_| Ok(true)).await.unwrap();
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
        session.squash_status(&keytag()).await.unwrap();
        let l2 = session
            .cache()
            .snapshot(&keytag())
            .unwrap()
            .l2
            .clone()
            .unwrap();
        assert_eq!((l2.squash, l2.held), (body(5, 2), 0));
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
        session.history.drain();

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
            .history
            .drain()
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
        session.history.drain();

        fake.quotes.lock().unwrap().push_back(Err(
            "data: channel : no receipt: submit a null squash first",
        ));
        let e = session
            .quote(&keytag(), "konduit", 993, vec![])
            .await
            .unwrap_err();
        assert!(l2::is_no_receipt(&e), "{e:#}");
        assert!(session.history.drain().is_empty());

        // Sent: accepted, as a squash at 0, 0, and logged so.
        fake.squashes.lock().unwrap().push_back(null_held());
        let outcome = session
            .squash(&keytag(), true, |_| Ok(false))
            .await
            .unwrap();
        assert_eq!(
            outcome,
            l2::SquashOutcome::Squashed {
                index: 0,
                amount: 0,
                locks: vec![],
            }
        );
        let events: Vec<Event> = session
            .history
            .drain()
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
