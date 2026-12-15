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
    Error,
    adaptor::Error as AdaptorError,
    config::{Config, NoAdaptor},
    confirm::{self, Confirm, Offer},
    core::{Hash, Keytag, Lock},
    io::{Io, staged_url},
    l1::{self, Intent, OpenIntent},
    l2,
    pay::{self, LockUsed, Paid, Payment},
    policy::Consent,
    resolve::{self, Candidate, ChannelSel, Known},
    state::State,
    status::{self, Status},
    view::{ChannelRef, Entry, QueueView, Step, Submitted, Unqueued},
};
use cardano_connector::CardanoConnector;
use cardano_wallet::Wallet;
use http_client::Transport;
use konduit_l2_dto::{info, squash};
use std::collections::BTreeMap;

pub struct Ctx<C, W, T: Transport, A> {
    pub config: Config,
    pub state: State,
    pub io: Io<C, W, T, A>,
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

impl<C, W, T, A> Ctx<C, W, T, A>
where
    C: CardanoConnector,
    W: Wallet,
    T: Transport,
    A: Confirm,
{
    /// The channel `keytag`, as a person names it.
    pub fn channel_ref(&self, keytag: &Keytag) -> ChannelRef {
        self.config.channel_ref(&self.state.cache, keytag, None)
    }

    /// What's saved: staged, and sent but not seen landing (as of the last look at the chain).
    pub fn queue_view(&self) -> QueueView {
        self.config.queue_view(&self.state)
    }

    // ---- choosing ---------------------------------------------------------

    /// The channel `given` names among ours as cached, or why there's none. Without a chain
    /// to ask, the error says the cache may be behind.
    pub fn channel(&self, given: Option<&ChannelSel>) -> Result<Keytag, resolve::Error> {
        let Ctx { config, state, io } = self;
        let known = Known {
            channels: &config.candidates(&state.cache),
            opening: &config.opening(state),
            cached: io.chain.is_none(),
        };
        resolve::channel(&known, given)
    }

    /// The queued channel `given` names; without one, the only one queued.
    pub fn queued(&self, given: Option<&ChannelSel>) -> Result<Keytag, resolve::Error> {
        let Ctx { config, state, .. } = self;
        let queued: Vec<Candidate> = config
            .queue_view(state)
            .queued
            .into_iter()
            .map(|e| Candidate {
                at: e.channel,
                stage: "queued".to_string(),
            })
            .collect();
        match (given, queued.as_slice()) {
            (None, [one]) => Ok(one.at.keytag.clone()),
            _ => resolve::channel(
                &Known {
                    channels: &queued,
                    opening: &[],
                    cached: false,
                },
                given,
            ),
        }
    }

    // ---- status -----------------------------------------------------------

    /// A [`Status`] report. Syncs with the chain if there is one; else the cache stands in,
    /// and `chain_error` (ignored with a chain) says why there's none. Asks every named adaptor
    /// afresh, and each channel's adaptor where its squash stands. Signs and submits nothing.
    pub async fn status(&mut self, chain_error: Option<String>) -> Status {
        let Ctx { config, state, io } = self;
        let mut l1_error = match io.chain {
            Some(_) => None,
            None => Some(chain_error.unwrap_or_else(|| "no chain backend".to_string())),
        };
        let mut wallet = status::Wallet::default();
        if let Some(payer) = &io.wallet {
            match payer.change_address().await {
                Ok(address) => wallet.address = Some(address.to_string()),
                Err(e) => wallet.error = Some(Error::wallet(e).to_string()),
            }
            match payer.utxos(None).await {
                Ok(utxos) => {
                    let utxos = utxos.unwrap_or_default();
                    wallet.lovelace = Some(utxos.values().map(|o| o.value().lovelace()).sum());
                }
                Err(e) => wallet.error = Some(Error::wallet(e).to_string()),
            }
        }
        // Every named adaptor, asked afresh: which answer is part of the report.
        let mut adaptors = BTreeMap::new();
        for (name, url) in &config.adaptors {
            let error = io
                .sync_info(config, state, name)
                .await
                .err()
                .map(|e| why(&e));
            let adaptor = status::Adaptor {
                url: url.clone(),
                reachable: error.is_none(),
                error,
            };
            adaptors.insert(name.clone(), adaptor);
        }
        // The queue is settled too, so a tx that landed no longer shows as in flight.
        if l1_error.is_none()
            && let Err(e) = async {
                io.sync_l1(config, state).await?;
                let url = staged_url(config, state);
                io.queue(config, state, url.as_deref()).await
            }
            .await
        {
            l1_error = Some(e.to_string());
        }

        let mut channels = Vec::new();
        for candidate in config.candidates(&state.cache) {
            let keytag = candidate.at.keytag.clone();
            let mut l2_error = None;
            let l2_status = match config.adaptor_of(&state.cache, &keytag) {
                Err(NoAdaptor::Several { .. }) => status::L2Status::AdaptorAmbiguous,
                Err(_) => status::L2Status::AdaptorUnknown,
                Ok(name) if !adaptors[&name].reachable => status::L2Status::AdaptorUnreachable,
                Ok(_) => match io.squash_status(config, state, &keytag).await {
                    Ok(_) => status::L2Status::Fetched,
                    Err(e) => match e.adaptor() {
                        Some(AdaptorError::NoChannel) => status::L2Status::NotSeen,
                        Some(AdaptorError::NoReceipt) => status::L2Status::NoSquash,
                        _ => {
                            l2_error = Some(why(&e));
                            status::L2Status::Failed
                        }
                    },
                },
            };
            let Some(snapshot) = state.cache.snapshot(&keytag) else {
                continue;
            };
            channels.push(status::Channel {
                l1: Some(status::L1 {
                    stage: snapshot.l1.stage.label().to_string(),
                    amount: snapshot.l1.amount,
                }),
                l2: snapshot.l2.as_ref().map(|l2| status::L2 {
                    squash_amount: l2.squash.amount(),
                    squash_index: l2.squash.index(),
                    held: l2.held,
                    spendable: snapshot.spendable(),
                    seen_at_ms: u64::from(l2.seen_at),
                }),
                l2_status: Some(l2_status),
                l2_error,
                can: l1::consumer_can(&snapshot.l1.stage, snapshot.l1.amount),
                ..status::Channel::opening(candidate.at)
            });
        }
        // What's queued and in flight, per channel; one not on chain yet is opening.
        for (entry, txid) in config.on_queue(state) {
            let i = match channels
                .iter()
                .position(|c| c.at.keytag == entry.channel.keytag)
            {
                Some(i) => i,
                None => {
                    channels.push(status::Channel::opening(entry.channel));
                    channels.len() - 1
                }
            };
            match txid {
                Some(txid) => channels[i].in_flight = Some(txid),
                None => channels[i].queued = Some(entry.step),
            }
        }

        Status {
            wallet,
            adaptors,
            l1_source: match l1_error {
                None => status::Source::Chain,
                Some(_) => status::Source::Cache,
            },
            l1_error,
            channels,
        }
    }

    /// Asks the named adaptor who it is and on what terms, and remembers the answer.
    pub async fn sync_info(&mut self, name: &str) -> Result<info::Response, Error> {
        let Ctx { config, state, io } = self;
        io.sync_info(config, state, name).await
    }

    // ---- l1 -------------------------------------------------------------

    /// Scans the chain for our channels (those of any key on the keyring), overwriting their
    /// snapshots, and asks every named adaptor not heard from yet who it is (so each channel's
    /// adaptor can be told by its key). One that can't be reached is left for `status` to tell.
    pub async fn sync_l1(&mut self) -> Result<(), Error> {
        let Ctx { config, state, io } = self;
        io.sync_l1(config, state).await
    }

    // ---- l1 queue ---------------------------------------------------------

    /// As [`Self::queue_view`], after settling what the chain now shows landed.
    pub async fn sync_queue(&mut self) -> Result<QueueView, Error> {
        let Ctx { config, state, io } = self;
        let url = crate::io::staged_url(config, state);
        io.queue(config, state, url.as_deref()).await?;
        Ok(config.queue_view(state))
    }

    /// Queues opening the channel `keytag` (so, with its key) with the named adaptor, on the
    /// terms it states now: asked afresh, and kept with the open. Signs and submits nothing.
    pub async fn queue_open(
        &mut self,
        name: &str,
        keytag: &Keytag,
        amount: u64,
    ) -> Result<Entry, Error> {
        let Ctx { config, state, io } = self;
        if state.cache.snapshot(keytag).is_some() {
            return Err(l1::Error::OnChain(keytag.clone()).into());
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
            return Err(l1::Error::QueuedToOpen(keytag.clone()).into());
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
    pub async fn queue_step(&mut self, keytag: &Keytag, intent: Intent) -> Result<Entry, Error> {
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
    pub fn unqueue(&mut self, which: Unqueue) -> Result<Unqueued, Error> {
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
                    return Err(l1::Error::NotInFlight(txid).into());
                }
                out.forgot.push(txid.to_string());
            }
            Unqueue::Channel(keytag) => {
                let only = state.queue.staged.take_channel(&keytag);
                if only.is_empty() {
                    return Err(l1::Error::NotQueued(keytag).into());
                }
                out.dropped = config.entries(&state.cache, &only);
            }
        }
        Ok(out)
    }

    /// Picks what's queued into a tx, as of now; shows it (what goes in, what stays queued and
    /// why) to be confirmed; then builds, signs and submits it. Fails if nothing can go in. It
    /// stays in flight until a look at the chain shows it landed.
    pub async fn submit(&mut self) -> Result<Submitted, Error> {
        let Ctx { config, state, io } = self;
        let (queue, preview) = io.pick(config, state).await?;
        confirm::agree(&io.confirm, false, Offer::Submit(&preview)).await?;
        io.send(config, state, queue, preview).await
    }

    // ---- l2 -------------------------------------------------------------

    /// The name of the adaptor serving `keytag`. If what's cached doesn't tell one adaptor,
    /// the named adaptors not heard from yet are asked first.
    pub async fn serving(&mut self, keytag: &Keytag) -> Result<String, Error> {
        let Ctx { config, state, io } = self;
        io.serving(config, state, keytag).await
    }

    /// Where the inbound leg stands: what the adaptor expects signed next, and the unlocked
    /// cheques a pending payment has resolved into. Signs nothing; what it shows held is
    /// recorded in the snapshot.
    pub async fn squash_status(&mut self, keytag: &Keytag) -> Result<squash::Response, Error> {
        let Ctx { config, state, io } = self;
        io.squash_status(config, state, keytag).await
    }

    /// Squashes, sending the null squash first: signs what the adaptor proposes if the policy or
    /// the user agrees ([`Io::squash`]).
    pub async fn squash(&mut self, keytag: &Keytag) -> Result<l2::SquashOutcome, Error> {
        let Ctx { config, state, io } = self;
        io.squash(config, state, keytag, true).await
    }

    /// Pays on `keytag`: refused at once if the lock is already used ([`LockUsed`]); squashes
    /// first if the policy says so (else an adaptor that needs a squash refuses the quote,
    /// saying so); quotes; goes ahead if the policy or the user agrees; checks the invoice
    /// hasn't run out meanwhile; commits; then squashes, which may fail without undoing the
    /// payment (`squash_error`).
    pub async fn pay(&mut self, keytag: &Keytag, payment: Payment) -> Result<Paid, Error> {
        self.pay_inner(keytag, payment, None).await
    }

    /// Pay with a hard total debit limit. Leave pending cheques unsquashed so
    /// the caller can recover the unlocked proof first.
    pub async fn pay_for_proof(
        &mut self,
        keytag: &Keytag,
        payment: Payment,
        max_debit: u64,
    ) -> Result<Paid, Error> {
        self.pay_inner(keytag, payment, Some(max_debit)).await
    }

    async fn pay_inner(
        &mut self,
        keytag: &Keytag,
        payment: Payment,
        max_debit: Option<u64>,
    ) -> Result<Paid, Error> {
        let Ctx { config, state, io } = self;
        lock_free(config, state, keytag, &payment.lock)?;
        if config.policy.squash == Consent::Auto {
            io.squash(config, state, keytag, true).await?;
            // The squash may show the lock paid: a commit that timed out went through.
            lock_free(config, state, keytag, &payment.lock)?;
        }
        let quote = io
            .quote(
                config,
                state,
                keytag,
                payment.rail,
                payment.amount,
                payment.quote,
            )
            .await?;
        if let Some(limit) = max_debit
            && quote.amount > limit
        {
            return Err(pay::Error::OverBudget {
                amount: quote.amount,
                limit,
            }
            .into());
        }
        let adaptor = io.serving(config, state, keytag).await?;
        let offer = Offer::Pay {
            adaptor: &adaptor,
            ask: &payment.ask,
            quote: &quote,
        };
        let accepted = config.policy.pay(&quote) == Consent::Auto;
        confirm::agree(&io.confirm, accepted, offer).await?;
        if payment.expires.is_some_and(|at| at <= l2::now()) {
            return Err(pay::Error::Expired.into());
        }
        let outcome = io
            .commit(
                config,
                state,
                keytag,
                payment.rail,
                payment.lock,
                &quote,
                payment.commit,
            )
            .await?;
        // The cheque is out: a squash that fails now doesn't undo that, so it is reported.
        let (squash, squash_error) = if max_debit.is_some() && outcome.secret().is_none() {
            (None, None)
        } else {
            match io.squash(config, state, keytag, false).await {
                Ok(squash) => (Some(squash), None),
                Err(e) => (None, Some(why(&e))),
            }
        };
        Ok(Paid {
            channel: config.channel_ref(&state.cache, keytag, None),
            ask: payment.ask,
            quote,
            outcome,
            squash,
            squash_error,
        })
    }
}

/// Refused ([`LockUsed`]) if a live cheque already has `lock` ([`State::lock_used`]).
fn lock_free(
    config: &Config,
    state: &State,
    keytag: &Keytag,
    lock: &Lock,
) -> Result<(), pay::Error> {
    match state.lock_used(keytag, lock) {
        Some(stub) => Err(LockUsed {
            on: config.channel_ref(&state.cache, &stub.keytag, None).tag,
            index: stub.index,
            squashed: state.is_squashed(&stub.keytag, stub.index),
        }
        .into()),
        None => Ok(()),
    }
}

/// What a failure says where the report already names the adaptor: what it answered, if it
/// answered, else the whole error.
fn why(e: &Error) -> String {
    e.adaptor()
        .map_or_else(|| e.to_string(), ToString::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Input, KONDUIT_VALIDATOR, Output};
    use crate::{
        core::{Duration, Lock, SquashBody},
        history::{Event, History, StageKind, TxKind, Via},
        keyring::Keyring,
        stubs::{Stub, StubChange},
    };
    use cardano_sdk::{Network, ProtocolParameters, Transaction, transaction::state};
    use cardano_wallet::Embedded;
    use http_client::codec;
    use konduit_core::{Indexes, Squash, SquashProposal, Stage};
    use konduit_l2_dto::{AdaptorChannelParameters, info::TosInfo, info::TxHelp};
    use konduit_l2_dto::{commit, quote};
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
            anyhow::bail!("these tests submit nothing")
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

    /// Says yes to everything.
    struct Yes;

    impl Confirm for Yes {
        async fn confirm(&self, _: &Offer<'_>) -> Result<bool, crate::confirm::Error> {
            Ok(true)
        }
    }

    type Test = Ctx<Arc<Chain>, Embedded<Chain>, Fake, Yes>;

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
            Yes,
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
        let Error::Stage(l1::StageError::Refused { stage, .. }) = &err else {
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
        let err = ctx.submit().await.err().unwrap();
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
        ctx.squash(&keytag()).await.unwrap();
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

        ctx.io
            .commit(
                &ctx.config,
                &mut ctx.state,
                &keytag(),
                "konduit",
                paid,
                &quote(1),
                vec![],
            )
            .await
            .unwrap();
        let e = ctx
            .io
            .commit(
                &ctx.config,
                &mut ctx.state,
                &keytag(),
                "konduit",
                refused,
                &quote(2),
                vec![],
            )
            .await
            .unwrap_err();
        let Some(AdaptorError::Refused(error)) = e.adaptor() else {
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

    /// F7: a commit timed out but went through. Paying the invoice again, the squash before
    /// the quote shows it paid: refused as paid, not as a lock committed elsewhere.
    #[tokio::test]
    async fn paying_again_after_a_squash_shows_it_paid() {
        let (mut ctx, chain, fake) = ctx();
        ctx.config.policy.squash = Consent::Auto;
        on_chain(&chain, 7, 10_000_000);
        ctx.sync_l1().await.unwrap();
        let lock = Lock([5; 32]);
        ctx.state.stubs.record(
            lock,
            Stub {
                keytag: keytag(),
                index: 1,
                timeout: l2::now().saturating_add(Duration::from_secs(3600)),
            },
        );
        // The adaptor holds our squash at index 1: the timed-out cheque, squashed.
        fake.squashes
            .lock()
            .unwrap()
            .push_back(squash::Response::Incomplete(SquashProposal {
                proposal: body(1_000, 1),
                current: signed(body(1_000, 1)),
                unlockeds: vec![],
                lockeds: vec![],
            }));
        let payment = Payment {
            ask: crate::pay::Ask::Bln {
                invoice_msat: 1_000,
                amount: 1_000,
            },
            rail: "konduit",
            amount: 1_000,
            lock,
            quote: vec![],
            commit: vec![],
            expires: None,
        };
        let e = ctx.pay(&keytag(), payment).await.unwrap_err();
        let Error::Pay(pay::Error::LockUsed(used)) = &e else {
            panic!("{e}");
        };
        assert_eq!((used.index, used.squashed), (1, true));
        assert!(fake.quotes.lock().unwrap().is_empty(), "nothing quoted");
    }

    #[tokio::test]
    async fn proof_payment_checks_the_quoted_total_before_commit() {
        let (mut ctx, chain, fake) = ctx();
        on_chain(&chain, 7, 10_000_000);
        ctx.sync_l1().await.unwrap();
        fake.quotes.lock().unwrap().push_back(Ok(quote::Response {
            amount: 1_010,
            fee: 10,
            index: 1,
            relative_timeout: 60_000,
        }));
        fake.commits
            .lock()
            .unwrap()
            .push_back(Ok(commit::Response::Pending));
        let lock = Lock([8; 32]);
        let payment = Payment {
            ask: crate::pay::Ask::Bln {
                invoice_msat: 1_000,
                amount: 1_000,
            },
            rail: "konduit",
            amount: 1_000,
            lock,
            quote: vec![],
            commit: vec![],
            expires: None,
        };
        assert!(matches!(
            ctx.pay_for_proof(&keytag(), payment, 1_000).await,
            Err(Error::Pay(pay::Error::OverBudget {
                amount: 1_010,
                limit: 1_000
            }))
        ));
        assert_eq!(fake.commits.lock().unwrap().len(), 1);
        assert!(ctx.state.lock_used(&keytag(), &lock).is_none());
    }

    /// F3: an elapse queued before a tx can take it is refused saying from when it can.
    #[tokio::test]
    async fn an_elapse_too_early_says_from_when() {
        let (mut ctx, chain, _) = ctx();
        // Closed, its period up 5 s ago: inside the tx's validity window, so not yet.
        let elapse_at = l2::now().saturating_sub(Duration::from_secs(5));
        let channel = fixtures::channel(1, 10_000_000, Stage::Closed(0, vec![], elapse_at));
        chain.set(BTreeMap::from([(
            fixtures::input(7, 0),
            fixtures::output(&channel),
        )]));
        ctx.sync_l1().await.unwrap();
        ctx.queue_step(&keytag(), Intent::Elapse).await.unwrap();
        let e = ctx.submit().await.unwrap_err();
        let Error::L1(l1::Error::TooEarly { step, from, .. }) = &e else {
            panic!("{e}");
        };
        assert_eq!(*step, "elapse");
        let window = ctx.config.l1_tuning.window;
        assert_eq!(
            *from,
            elapse_at
                .saturating_add(window)
                .saturating_add(Duration::from_millis(1))
        );
        let tag = crate::view::tag_label(&keytag().split().1);
        assert_eq!(
            e.to_string(),
            format!("channel {tag}: too early to elapse: from {from}")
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
            .io
            .quote(
                &ctx.config,
                &mut ctx.state,
                &keytag(),
                "konduit",
                993,
                vec![],
            )
            .await
            .unwrap_err();
        assert!(matches!(e.adaptor(), Some(AdaptorError::NoReceipt)), "{e}");
        assert!(ctx.state.history.drain().is_empty());

        // Sent: accepted, as a squash at 0, 0, and logged so.
        fake.squashes.lock().unwrap().push_back(null_held());
        let outcome = ctx.squash(&keytag()).await.unwrap();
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
