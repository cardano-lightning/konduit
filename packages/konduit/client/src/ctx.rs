//! A consumer's context: everything an operation needs, in three parts. [`Config`] is what
//! it's told, [`State`] what it keeps, [`Io`] how it reaches the world. [`l1::Client`] and
//! [`l2::Client`] stay stateless and usable on their own.
//!
//! Borrowing rule: a `Ctx` method is one user action. It takes `self` apart
//! (`let Ctx { config, state, io } = self;`) and everything it calls works on the parts (their
//! methods; the shared steps are on [`Io`]), so no `Ctx` method calls another.
//!
//! Channels are addressed by [`Keytag`] (our key and the channel's tag), so one context serves
//! several keys.

use crate::{
    adaptor::Error as AdaptorError,
    cache::{L1Snapshot, Snapshot},
    config::Config,
    core::{Hash, Keytag, Lock, SquashBody},
    history::{Event, StageKind, TxKind, Via},
    io::Io,
    l1::{self, Intent, OpenIntent},
    l2,
    state::State,
    stubs::StubChange,
    view::{ChannelRef, Entry, Kept, Preview, QueueView, Step, Submitted, Unqueued},
};
use anyhow::{Result, bail};
use cardano_connector::CardanoConnector;
use cardano_wallet::Wallet;
use http_client::Transport;
use konduit_core::VerifyingKey;
use konduit_l2_dto::{commit, info, quote, squash};
use konduit_tx2::{Queue, Ref};
use std::collections::{BTreeMap, BTreeSet};

pub struct Ctx<C, W, T: Transport> {
    pub config: Config,
    pub state: State,
    pub io: Io<C, W, T>,
}

/// What's queued, picked into a tx ([`Ctx::pick_queued`]): not yet built or signed.
pub struct Picked {
    queue: Queue,
    pub preview: Preview,
}

/// What [`Ctx::unqueue`] drops.
pub enum Unqueue {
    /// What's staged for one channel.
    Channel(Keytag),
    /// A sent tx, forgotten: its channels may be picked again.
    Tx(Hash<32>),
    /// Everything staged, and every sent tx forgotten.
    All,
}

impl<C, W, T> Ctx<C, W, T>
where
    C: CardanoConnector,
    W: Wallet,
    T: Transport,
    T::Error: Into<anyhow::Error>,
{
    /// The channel `keytag`, as a person names it.
    pub fn channel_ref(&self, keytag: &Keytag) -> ChannelRef {
        self.config.channel_ref(&self.state.cache, keytag, None)
    }

    /// What's saved: staged, and sent but not seen landing (as of the last look at the chain).
    pub fn queue_view(&self) -> QueueView {
        self.config.queue_view(&self.state)
    }

    /// Asks the named adaptor who it is and on what terms, and remembers the answer.
    pub async fn sync_info(&mut self, name: &str) -> Result<info::Response> {
        let Ctx { config, state, io } = self;
        io.sync_info(config, state, name).await
    }

    // ---- l1 -------------------------------------------------------------

    /// Scans the chain for our channels (those of any key on the keyring), overwriting their
    /// snapshots, and asks every named adaptor not heard from yet who it is (so each channel's
    /// adaptor can be told by its key). One that can't be reached is left for `status` to tell.
    pub async fn sync_l1(&mut self) -> Result<()> {
        let Ctx { config, state, io } = self;
        if config.keyring.is_empty() {
            bail!("the keyring is empty, so no channel is ours to look for");
        }
        io.sync_unheard(config, state).await;

        let keyring = &config.keyring;
        let channels: Vec<_> = io
            .l1(&config.l1_tuning)?
            .channels(|key| keyring.has(key), None)
            .await?
            .collect();

        let now = l2::now();
        let mut seen = BTreeSet::new();
        for (out_ref, channel) in channels {
            let keytag = channel.keytag();
            let adaptor_key = channel.constants().sub_vkey;
            let amount = channel.amount();

            let prior = state.cache.snapshot(&keytag).cloned();
            if prior.as_ref().is_none_or(|p| p.l1.out_ref != out_ref) {
                state.log(Event::Observed {
                    keytag: keytag.clone(),
                    stage: StageKind::from(channel.stage()),
                    amount,
                    txid: out_ref.transaction_id(),
                });
            }
            // What the adaptor showed stands, unless the chain names another adaptor.
            let l2 = prior
                .filter(|p| p.adaptor_key == adaptor_key)
                .and_then(|p| p.l2);
            state.cache.insert_snapshot(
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
        let gone: Vec<(Keytag, Hash<32>)> = state
            .cache
            .snapshots()
            .filter(|(k, _)| !seen.contains(*k))
            .map(|(k, s)| (k.clone(), s.l1.out_ref.transaction_id()))
            .collect();
        for (keytag, txid) in gone {
            state.cache.remove_snapshot(&keytag);
            state.log(Event::Gone { keytag, txid });
        }

        Ok(())
    }

    // ---- l1 queue ---------------------------------------------------------

    /// As [`Self::queue_view`], after settling what the chain now shows landed.
    pub async fn sync_queue(&mut self) -> Result<QueueView> {
        let Ctx { config, state, io } = self;
        let url = staged_url(config, state);
        io.queue(config, state, url.as_deref()).await?;
        Ok(config.queue_view(state))
    }

    /// Queues opening the channel `keytag` (so, with its key) with the named adaptor, on the
    /// terms it states now: asked afresh, and kept with the open. Signs and submits nothing.
    pub async fn queue_open(&mut self, name: &str, keytag: &Keytag, amount: u64) -> Result<Entry> {
        let Ctx { config, state, io } = self;
        if state.cache.snapshot(keytag).is_some() {
            bail!("channel {keytag} is already on chain");
        }
        let info = io.sync_info(config, state, name).await?;
        let url = config.url(name)?;
        let params = &info.channel_parameters;
        let (key, tag) = keytag.split();
        let open = OpenIntent {
            tag,
            sub_vkey: params.adaptor_key,
            close_period: params.close_period,
            amount,
        };
        let mut queue = io.queue(config, state, Some(&url)).await?;
        if queue.opens().contains_key(keytag) {
            bail!("channel {keytag} is already queued to open");
        }
        l1::stage(&mut queue, &key, vec![open], &BTreeMap::new())?;
        state.queue = queue.save();
        Ok(Entry {
            channel: config.channel_ref(&state.cache, keytag, Some(params.adaptor_key)),
            step: Step::Open { amount },
        })
    }

    /// Queues `intent` on our channel `keytag`, if the chain shows a stage that can take it
    /// (a time bound waits for the pick). Replaces a step queued for it before. Signs and
    /// submits nothing.
    pub async fn queue_step(&mut self, keytag: &Keytag, intent: Intent) -> Result<Entry> {
        let Ctx { config, state, io } = self;
        let (key, tag) = keytag.split();
        let url = config.url_of(&state.cache, keytag);
        let mut queue = io.queue(config, state, url.as_deref()).await?;
        l1::stage(&mut queue, &key, vec![], &BTreeMap::from([(tag, intent)]))?;
        state.queue = queue.save();
        Ok(Entry {
            channel: config.channel_ref(&state.cache, keytag, None),
            step: Step::Want(intent.want()),
        })
    }

    /// Drops from the queue, as `which` says; what went. Reads no chain.
    pub fn unqueue(&mut self, which: Unqueue) -> Result<Unqueued> {
        let Ctx { config, state, .. } = self;
        let mut out = Unqueued::default();
        match which {
            Unqueue::All => {
                let all = std::mem::take(&mut state.queue);
                out.dropped = config.entries(&state.cache, &all.staged);
                out.forgot = all.in_flight.keys().map(|t| t.to_string()).collect();
            }
            Unqueue::Tx(txid) => {
                if state.queue.in_flight.remove(&txid).is_none() {
                    bail!("no tx {txid} is in flight");
                }
                out.forgot.push(txid.to_string());
            }
            Unqueue::Channel(keytag) => {
                let only = state.queue.staged.take_channel(&keytag);
                if only.is_empty() {
                    bail!("nothing queued for channel {keytag}");
                }
                out.dropped = config.entries(&state.cache, &only);
            }
        }
        Ok(out)
    }

    /// Picks what's queued into a tx, as of now: what goes in, and what stays queued and why.
    /// Fails if nothing can go in. Build, sign and submit it with [`Ctx::submit_queued`].
    pub async fn pick_queued(&mut self) -> Result<Picked> {
        let Ctx { config, state, io } = self;
        if state.queue.staged.is_empty() {
            bail!("nothing is queued");
        }
        let url = staged_url(config, state);
        let mut queue = io.queue(config, state, url.as_deref()).await?;
        let interval = l1::window(config.l1_tuning.window);
        let picked = queue.pick(interval.clone());
        let blocked: BTreeMap<Ref, String> = queue
            .blocked(&interval)
            .into_iter()
            .map(|(r, why)| (r, why.to_string()))
            .collect();
        // `save` folds the picked batch back into staged: leave it out, it goes in the tx.
        let picked_keytags: BTreeSet<Keytag> = queue.picked().keytags().collect();
        let kept: Vec<Kept> = config
            .entries(&state.cache, &queue.save().staged)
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
        let send = config.entries(&state.cache, queue.picked());
        Ok(Picked {
            queue,
            preview: Preview { send, kept },
        })
    }

    /// Builds what `picked` holds, signs it (wallet, and every keyring key it needs) and
    /// submits it. It stays in flight until a look at the chain shows it landed.
    pub async fn submit_queued(&mut self, picked: Picked) -> Result<Submitted> {
        let Ctx { config, state, io } = self;
        let Picked { mut queue, preview } = picked;
        let keytags: Vec<Keytag> = queue.picked().keytags().collect();
        let signers = queue.picked_signers();
        let wallet = io.wallet()?;
        let (mut tx, wallet_vk) = io.l1(&config.l1_tuning)?.build(&mut queue, wallet).await?;
        for signer in signers.into_iter().filter(|s| s != &wallet_vk) {
            let key = VerifyingKey::from(signer);
            let signature = config.keyring.sign(&key, tx.id().as_ref()).await?;
            tx.add_witness(signer, cardano_sdk::Signature::from(signature));
        }
        let txid = wallet.submit(&tx).await?;
        // Built: in flight in the queue, whether or not the node took it.
        state.queue = queue.save();
        state.log(Event::Submitted {
            kind: TxKind::Staged,
            keytags,
            txid,
        });
        Ok(Submitted {
            txid: txid.to_string(),
            carried: preview.send,
            kept: preview.kept,
        })
    }

    // ---- l2 -------------------------------------------------------------

    /// The name of the adaptor serving `keytag`. If what's cached doesn't tell one adaptor,
    /// the named adaptors not heard from yet are asked first.
    pub async fn serving(&mut self, keytag: &Keytag) -> Result<String> {
        let Ctx { config, state, io } = self;
        io.serving(config, state, keytag).await
    }

    pub async fn quote(
        &mut self,
        keytag: &Keytag,
        rail: &str,
        amount: u64,
        instruction: Vec<u8>,
    ) -> Result<quote::Response> {
        let Ctx { config, state, io } = self;
        let adaptor = io.adaptor_for(config, state, keytag).await?;
        let signer = config.keyring.signer(&keytag.split().0)?;
        l2::Client::new(&adaptor, &signer)
            .quote(rail, amount, instruction)
            .await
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
        let Ctx { config, state, io } = self;
        let adaptor = io.adaptor_for(config, state, keytag).await?;
        let signer = config.keyring.signer(&keytag.split().0)?;
        let outcome = l2::Client::new(&adaptor, &signer)
            .commit(
                &mut state.stubs,
                &mut io.save,
                rail,
                lock,
                quote,
                instruction,
            )
            .await;
        // The commit ran the stubs' gc, whatever came of it.
        state.note_timeouts();
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(e) => match AdaptorError::of(&e) {
                // Only the adaptor saying no (4xx) means nothing went out.
                Some(AdaptorError::Refused(error)) if error.status < 500 => {
                    state.log(Event::Failed {
                        keytag: keytag.clone(),
                        lock,
                        slug: error.slug.clone(),
                    });
                    return Err(e);
                }
                Some(
                    AdaptorError::NoChannel
                    | AdaptorError::NoReceipt
                    | AdaptorError::Request(_)
                    | AdaptorError::QuoteFailed(_),
                ) => return Err(e),
                Some(AdaptorError::Rejected { status, .. }) if status.starts_with('4') => {
                    return Err(e);
                }
                // The cheque went out and no answer says it failed (timed out, link dropped,
                // 5xx, unreadable): it may still be paid. Pending, and a squash will tell.
                Some(_) => {
                    tracing::warn!(lock = %lock, cause = %e, "l2.commit_unanswered");
                    commit::Response::Pending
                }
                // Not from sending: the stubs or the signer refused first.
                None => return Err(e),
            },
        };
        // The cheque is out: held until a squash exchange says otherwise.
        if let Some(l2) = state.cache.snapshot_mut(keytag).and_then(|s| s.l2.as_mut()) {
            l2.held = l2.held.saturating_add(quote.amount);
        }
        state.log(Event::Committed {
            keytag: keytag.clone(),
            rail: rail.to_string(),
            lock,
            index: quote.index,
            amount: quote.amount,
            fee: quote.fee,
        });
        if outcome.secret().is_some() {
            state.log(Event::Resolved {
                keytag: keytag.clone(),
                lock,
                via: Via::Commit,
            });
        }
        Ok(outcome)
    }

    /// Where the inbound leg stands: what the adaptor expects signed next, and the unlocked
    /// cheques a pending payment has resolved into. Signs nothing; what it shows held is
    /// recorded in the snapshot.
    pub async fn squash_status(&mut self, keytag: &Keytag) -> Result<squash::Response> {
        let Ctx { config, state, io } = self;
        io.squash_status(config, state, keytag).await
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
        let Ctx { config, state, io } = self;
        let (status, null) = if null_first {
            let known = state.cache.snapshot(keytag).is_some_and(|s| s.l2.is_some());
            let adaptor = io.adaptor_for(config, state, keytag).await?;
            let signer = config.keyring.signer(&keytag.split().0)?;
            let status = l2::Client::new(&adaptor, &signer)
                .squash(SquashBody::default())
                .await?;
            let first = !known && l2::holds_null_squash(&status);
            if first {
                state.log(Event::Squashed {
                    keytag: keytag.clone(),
                    index: 0,
                    amount: 0,
                    resolved: 0,
                });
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
                io.squash_status(config, state, keytag).await?,
                l2::SquashOutcome::Unchanged,
            )
        };
        let and_confirm = confirm(&status)?;

        let now = l2::now();
        state.stubs.commit(StubChange::Gc { now }, &mut io.save)?;
        state.note_timeouts();
        let adaptor = io.adaptor_for(config, state, keytag).await?;
        let signer = config.keyring.signer(&keytag.split().0)?;
        let l2::Synced {
            squashed,
            signed,
            standing,
        } = l2::Client::new(&adaptor, &signer)
            .sync_tracked(status, and_confirm, &state.stubs)
            .await?;
        if let Some(standing) = &standing {
            state.record_l2(keytag, standing);
            if signed {
                state.log(Event::Squashed {
                    keytag: keytag.clone(),
                    index: standing.squash.index(),
                    amount: standing.squash.amount(),
                    resolved: squashed.len() as u64,
                });
            }
        }
        for lock in &squashed {
            state.log(Event::Resolved {
                keytag: keytag.clone(),
                lock: *lock,
                via: Via::Squash,
            });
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
}

/// The url of the adaptor serving the first staged channel that has one.
fn staged_url(config: &Config, state: &State) -> Option<String> {
    state
        .queue
        .staged
        .keytags()
        .find_map(|k| config.url_of(&state.cache, &k))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Input, KONDUIT_VALIDATOR, Output};
    use crate::{core::Duration, history::History, keyring::Keyring, stubs::Stub};
    use cardano_sdk::{Network, ProtocolParameters, Transaction, transaction::state};
    use cardano_wallet::Embedded;
    use http_client::codec;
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

    type Test = Ctx<Arc<Chain>, Embedded<Chain>, Fake>;

    fn ctx() -> (Test, Arc<Chain>, Fake) {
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
        let mut io = Io::new(
            move |url| http_client::Client::new(http.clone(), codec::Json, url.to_string()),
            Box::new(|_: &StubChange| Ok(())),
        );
        io.chain = Some(chain.clone());
        io.wallet = Some(wallet);
        let ctx = Ctx {
            config: Config::new(
                BTreeMap::from([("a".to_string(), URL.to_string())]),
                keyring,
            ),
            state: State::default(),
            io,
        };
        (ctx, chain, fake)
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
        let (mut ctx, chain, _) = ctx();
        on_chain(&chain, 7, 10_000_000);
        ctx.sync_l1().await.unwrap();
        let lock = Lock([7; 32]);
        let other = Keytag::new(&keytag().split().0, &konduit_core::Tag::from(b"x".to_vec()));
        let stub = Stub {
            keytag: keytag(),
            index: 1,
            timeout: l2::now().saturating_add(Duration::from_secs(3600)),
        };
        assert_eq!(ctx.state.lock_used(&keytag(), &lock), None, "new");
        ctx.state.stubs.record(lock, stub.clone());

        assert_eq!(
            ctx.state.lock_used(&keytag(), &lock),
            None,
            "not squashed: a retry"
        );
        assert_eq!(
            ctx.state.lock_used(&other, &lock),
            Some(stub.clone()),
            "other channel"
        );
        ctx.state.record_l2(
            &keytag(),
            &l2::Standing {
                squash: body(0, 1),
                held: 0,
            },
        );
        assert!(ctx.state.is_squashed(&keytag(), 1));
        assert_eq!(
            ctx.state.lock_used(&keytag(), &lock),
            Some(stub),
            "squashed: paid"
        );
    }

    #[tokio::test]
    async fn a_sync_overwrites_the_snapshot_with_the_chain() {
        let (mut ctx, chain, _) = ctx();

        on_chain(&chain, 7, 10_000_000);
        ctx.sync_l1().await.unwrap();
        let snapshot = ctx.state.cache.snapshot(&keytag()).unwrap().clone();
        assert_eq!(
            ctx.config.adaptor_of(&ctx.state.cache, &keytag()).unwrap(),
            "a"
        );
        assert_eq!(snapshot.adaptor_key, fixtures::vk(fixtures::ADAPTOR));
        let l1 = snapshot.l1;
        assert_eq!(
            (l1.stage.label(), l1.amount, l1.out_ref),
            ("Opened", 10_000_000, fixtures::input(7, 0))
        );

        // An add moved the channel to a new utxo: one snapshot still, overwritten.
        on_chain(&chain, 8, 12_000_000);
        ctx.sync_l1().await.unwrap();
        assert_eq!(ctx.state.cache.snapshots().count(), 1);
        let l1 = ctx.state.cache.snapshot(&keytag()).unwrap().l1.clone();
        assert_eq!((l1.amount, l1.out_ref), (12_000_000, fixtures::input(8, 0)));
        assert_eq!(ctx.state.history.len(), 2, "both observed");

        // The same utxo again: nothing new to observe.
        ctx.sync_l1().await.unwrap();
        assert_eq!(ctx.state.history.len(), 2);

        // Gone from the chain: gone from the cache, and recorded, by the last utxo seen.
        chain.set(BTreeMap::new());
        ctx.sync_l1().await.unwrap();
        assert!(ctx.state.cache.snapshot(&keytag()).is_none());
        assert_eq!(
            ctx.state.history.entries().last().unwrap().event,
            Event::Gone {
                keytag: keytag(),
                txid: fixtures::input(8, 0).transaction_id()
            }
        );
    }

    #[tokio::test]
    async fn queueing_a_step_submits_nothing_and_checks_the_stage() {
        let (mut ctx, chain, _) = ctx();
        on_chain(&chain, 7, 10_000_000);
        ctx.sync_l1().await.unwrap();

        ctx.queue_step(&keytag(), Intent::Close).await.unwrap();
        let staged = |s: &Test| {
            s.state
                .queue
                .staged
                .wants()
                .values()
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(staged(&ctx), [Want::Close]);
        // Another step on the channel replaces it.
        ctx.queue_step(&keytag(), Intent::Add(1_000_000))
            .await
            .unwrap();
        assert_eq!(staged(&ctx), [Want::Add { amount: 1_000_000 }]);
        assert!(
            !ctx.state
                .history
                .entries()
                .iter()
                .any(|e| matches!(e.event, Event::Submitted { .. })),
            "nothing submitted"
        );

        // An opened channel can't elapse: refused, typed, with what it can do.
        let err = ctx.queue_step(&keytag(), Intent::Elapse).await.unwrap_err();
        let Some(l1::StageError::Refused { stage, .. }) = err.downcast_ref() else {
            panic!("{err:#}");
        };
        assert_eq!(stage, "Opened");
        assert_eq!(staged(&ctx), [Want::Add { amount: 1_000_000 }]);

        let gone = ctx.unqueue(Unqueue::Channel(keytag())).unwrap();
        assert_eq!(gone.dropped.len(), 1);
        assert!(ctx.state.queue.staged.is_empty());
        assert!(ctx.unqueue(Unqueue::Channel(keytag())).is_err());
    }

    #[tokio::test]
    async fn nothing_queued_is_nothing_to_pick() {
        let (mut ctx, _, _) = ctx();
        let err = ctx.pick_queued().await.err().unwrap();
        assert_eq!(err.to_string(), "nothing is queued");
    }

    #[tokio::test]
    async fn submitted_and_observed_are_linked_by_txid() {
        let (mut ctx, chain, _) = ctx();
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
        ctx.state.history = history;

        on_chain(&chain, 7, 10_000_000);
        ctx.sync_l1().await.unwrap();
        // Someone else moved it on: an observation no submission of ours matches.
        on_chain(&chain, 8, 9_000_000);
        ctx.sync_l1().await.unwrap();

        let observed: Vec<(Hash<32>, StageKind, u64)> = ctx
            .state
            .history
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
        let submitted: Vec<Hash<32>> = ctx
            .state
            .history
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
        let drained = ctx.state.history.drain();
        assert_eq!(drained.iter().map(|e| e.seq).collect::<Vec<_>>(), [0, 1, 2]);
        assert!(ctx.state.history.is_empty());
        on_chain(&chain, 9, 9_000_000);
        ctx.sync_l1().await.unwrap();
        assert_eq!(ctx.state.history.entries()[0].seq, 3);
    }

    #[tokio::test]
    async fn a_squash_overwrites_the_snapshot_with_the_adaptor() {
        let (mut ctx, chain, fake) = ctx();
        on_chain(&chain, 7, 10_000_000);
        ctx.sync_l1().await.unwrap();
        assert_eq!(ctx.state.cache.snapshot(&keytag()).unwrap().l2, None);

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
        ctx.squash(&keytag(), true, |_| Ok(true)).await.unwrap();
        assert!(fake.squashes.lock().unwrap().is_empty(), "both answered");

        let snapshot = ctx.state.cache.snapshot(&keytag()).unwrap().clone();
        let l2 = snapshot.l2.clone().unwrap();
        assert_eq!((&l2.squash, l2.held), (&body(5, 3), 0));
        assert_eq!(snapshot.spendable(), Some(10_000_000 - 5));

        // A later scan of the chain keeps what the adaptor showed.
        on_chain(&chain, 8, 12_000_000);
        ctx.sync_l1().await.unwrap();
        let snapshot = ctx.state.cache.snapshot(&keytag()).unwrap();
        assert_eq!(snapshot.l2, Some(l2));
        assert_eq!(snapshot.spendable(), Some(12_000_000 - 5));
    }

    #[tokio::test]
    async fn observing_l2_signs_nothing_and_records_the_squash_held() {
        let (mut ctx, chain, fake) = ctx();
        on_chain(&chain, 7, 10_000_000);
        ctx.sync_l1().await.unwrap();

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
        ctx.squash_status(&keytag()).await.unwrap();
        let l2 = ctx
            .state
            .cache
            .snapshot(&keytag())
            .unwrap()
            .l2
            .clone()
            .unwrap();
        assert_eq!((l2.squash, l2.held), (body(5, 2), 0));
        assert_eq!(fake.squashes.lock().unwrap().len(), 1, "nothing posted");
        let snapshot = ctx.state.cache.snapshot(&keytag()).unwrap();
        assert_eq!(snapshot.spendable(), Some(10_000_000 - 5));
        assert!(ctx.state.history.entries().iter().all(|e| e.event.is_l1()));
    }

    #[tokio::test]
    async fn commits_are_recorded_taken_resolved_or_refused() {
        let (mut ctx, chain, fake) = ctx();
        on_chain(&chain, 7, 10_000_000);
        ctx.sync_l1().await.unwrap();
        ctx.state.history.drain();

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

        ctx.commit(&keytag(), "konduit", paid, &quote(1), vec![])
            .await
            .unwrap();
        let e = ctx
            .commit(&keytag(), "konduit", refused, &quote(2), vec![])
            .await
            .unwrap_err();
        let Some(AdaptorError::Refused(error)) = AdaptorError::of(&e) else {
            panic!("{e:#}")
        };
        assert_eq!(error.slug, "unroutable");

        let events: Vec<Event> = ctx
            .state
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
        let (mut ctx, chain, fake) = ctx();
        on_chain(&chain, 7, 10_000_000);
        ctx.sync_l1().await.unwrap();
        ctx.state.history.drain();

        fake.quotes.lock().unwrap().push_back(Err(
            "data: channel : no receipt: submit a null squash first",
        ));
        let e = ctx
            .quote(&keytag(), "konduit", 993, vec![])
            .await
            .unwrap_err();
        assert!(l2::is_no_receipt(&e), "{e:#}");
        assert!(ctx.state.history.drain().is_empty());

        // Sent: accepted, as a squash at 0, 0, and logged so.
        fake.squashes.lock().unwrap().push_back(null_held());
        let outcome = ctx.squash(&keytag(), true, |_| Ok(false)).await.unwrap();
        assert_eq!(
            outcome,
            l2::SquashOutcome::Squashed {
                index: 0,
                amount: 0,
                locks: vec![],
            }
        );
        let events: Vec<Event> = ctx
            .state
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
