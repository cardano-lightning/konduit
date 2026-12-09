//! Each command, run: one handler per endpoint, taking its typed request and returning its
//! typed output, or a typed [`Error`]. Nothing here writes stdout; stderr only through
//! [`prompt`].

use crate::{
    args::{AdaptorCmd, ChannelSel, Cli, Cmd, L1Cmd, L2Cmd},
    config::{self, Config},
    connector,
    errors::{Cause, Error},
    kept::{Kept, Offline, Snapshot, client_json},
    output::{
        self, AdaptorInfo, Ask, InFlightTx, Info, Infos, Offer, Output, Paid, Preview, Pruned,
        QueueEntry, QueueView, SquashOffer, Squashed, Submitted, Unqueued,
    },
    policy::{Policy, Verdict},
    prompt,
    resolve::{self, Candidate, ChannelRef, Resolver},
    state::{self, StateCmd},
    status, store,
};
use anyhow::anyhow;
use cardano_connector::CardanoConnector;
use cardano_sdk::{Address, Credential, Hash, NetworkId, SigningKey, address::kind::Shelley};
use cardano_wallet::Embedded;
use konduit_client::{
    adaptor,
    book_keeper::{BookKeeper, ChequeBook},
    cache::Cache,
    history::History,
    keyring::Keyring,
    l1::{Intent, StageError},
    l2::{self, SquashOutcome},
    queue::{Open, Queued},
    session::{NoAdaptor, Session},
};
use konduit_core::{Duration, Keytag, VerifyingKey};
use konduit_l2_dto::{commit, quote, squash};
use konduit_tx2::step::Can;
use std::{collections::BTreeMap, sync::Arc};

type Result<T> = std::result::Result<T, Error>;

impl Cli {
    /// The command, with the config it runs under.
    pub async fn run(self) -> Result<Output> {
        let sources = self.config.sources(
            std::path::Path::new(config::DEFAULT_FILE),
            config::ENV_PREFIX,
        );
        let config: Config = sources.load().map_err(|e| Error::Config {
            files: sources
                .files
                .iter()
                .map(|f| f.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
            cause: Cause(anyhow::Error::from(e)),
        })?;
        Ctx {
            l1_tuning: config.l1_tuning(),
            names: Resolver {
                adaptors: config.adaptor_urls(),
                keys: config.keys,
            },
            cmd: self.cmd,
            yes: self.yes,
            wallet_key: config.wallet_key,
            ref_script_host: config.ref_script_host,
            cardano: config.cardano,
            state: config.state,
            policy: config.policy,
        }
        .run()
        .await
    }
}

/// A command and its config: what [`Ctx::run`] runs.
pub struct Ctx {
    cmd: Cmd,
    yes: bool,
    /// The named keys and adaptors.
    names: Resolver,
    wallet_key: SigningKey,
    ref_script_host: Option<Address<Shelley>>,
    cardano: Option<connector::Config>,
    l1_tuning: konduit_client::l1::Tuning,
    state: config::State,
    policy: Policy,
}

fn now_ms() -> u64 {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .expect("time since the epoch")
        .as_millis() as u64
}

/// What a failure says, without who said it (the key it is listed under names them).
fn why(e: &Error) -> String {
    match e {
        Error::Adaptor { error, .. } => error.to_string(),
        e => e.to_string(),
    }
}

impl Ctx {
    pub async fn run(&self) -> Result<Output> {
        match &self.cmd {
            Cmd::Info => out(self.info()),
            Cmd::Status => out(self.status().await?),
            Cmd::Adaptor {
                cmd: AdaptorCmd::Info { name },
            } => out(self.adaptor_info(name.as_deref()).await?),
            Cmd::State {
                cmd: StateCmd::Dump { which, to },
            } => Ok(Output::Raw(state::dump_to(&self.state, *which, *to)?)),
            Cmd::State {
                cmd: StateCmd::Prune { older_than_days },
            } => out(self.prune(*older_than_days)?),
            Cmd::L1 { cmd } => self.l1(cmd).await,
            Cmd::L2 { cmd } => self.l2(cmd).await,
        }
    }

    /// A session over what's kept on disk. The cheque book is recorded as it changes, before
    /// whatever it guards goes ahead; the cache and history are saved when it is dropped.
    fn session<C: CardanoConnector>(&self, connector: C) -> Result<Kept<C>> {
        let mut keyring = Keyring::new();
        for key in self.names.keys.values() {
            keyring.add(key.clone());
        }
        let (cache, cache_file) = Snapshot::load::<Cache>(&self.state.cache, true)?;
        let (history, history_file) = Snapshot::load::<History>(&self.state.history, true)?;
        // The queue is the user's intent: one that won't decode is refused, not dropped.
        let (queued, queue_file) = Snapshot::load::<Queued>(&self.state.queue, false)?;
        let book_path = &self.state.cheque_book;
        let (book, append_book) =
            store::open(book_path.clone(), ChequeBook::default, ChequeBook::apply)?;
        let mut keeper = BookKeeper::new(book);
        keeper.on_change(append_book);

        // One connector, shared: the session reads the chain through it, and the wallet
        // submits through it.
        let connector = Arc::new(connector);
        let wallet = Embedded::with_key(connector.clone(), self.wallet_key.clone(), None);
        let mut session = Session::new(
            self.names.adaptors.clone(),
            cache,
            keeper,
            keyring,
            wallet,
            connector,
            |url| client_json(url.to_string()),
        )
        .with_history(history)
        .with_queued(queued);
        session.set_l1_tuning(self.l1_tuning.clone());
        Ok(Kept {
            session,
            cache: cache_file,
            history: history_file,
            queue: queue_file,
        })
    }

    // ---- choosing ---------------------------------------------------------

    /// Our cached channels.
    fn candidates<C: CardanoConnector>(&self, s: &Kept<C>) -> Vec<Candidate> {
        s.cache()
            .snapshots()
            .filter(|(keytag, _)| s.keyring().has(&keytag.split().0))
            .map(|(keytag, snapshot)| Candidate {
                at: self.channel_ref(s, keytag),
                keytag: keytag.clone(),
                stage: snapshot.l1.stage.label().to_string(),
            })
            .collect()
    }

    fn channel<C: CardanoConnector>(
        &self,
        s: &Kept<C>,
        given: Option<&ChannelSel>,
    ) -> std::result::Result<Keytag, resolve::Error> {
        resolve::channel(&self.candidates(s), given)
    }

    /// As [`Self::channel`], but if the cache shows none, the chain is asked first.
    async fn channel_l1<C: CardanoConnector>(
        &self,
        s: &mut Kept<C>,
        given: Option<&ChannelSel>,
    ) -> Result<Keytag> {
        match self.channel(s, given) {
            Err(resolve::Error::NoChannel { .. }) => {
                s.sync_l1().await.map_err(Error::chain)?;
                Ok(self.channel(s, given)?)
            }
            other => Ok(other?),
        }
    }

    /// The channel `keytag`, as outputs name it.
    fn channel_ref<C: CardanoConnector>(&self, s: &Kept<C>, keytag: &Keytag) -> ChannelRef {
        let (key, tag) = keytag.split();
        let adaptor = match s.adaptor_of(keytag) {
            Ok(name) => name,
            Err(NoAdaptor::Unknown { .. }) => "?".to_string(),
            Err(NoAdaptor::Missing { key, .. }) => {
                format!("unknown {}", &key.to_string()[..8])
            }
            Err(NoAdaptor::Several { .. }) => "ambiguous".to_string(),
        };
        ChannelRef {
            keytag: keytag.to_string(),
            tag: resolve::tag_label(&tag),
            key: self.names.key_name(&key).unwrap_or("?").to_string(),
            adaptor,
        }
    }

    // ---- offline ----------------------------------------------------------

    /// The wallet's address, on the network `[cardano]` names (none without it).
    fn wallet_address(&self) -> Option<Address<Shelley>> {
        let network = self.cardano.as_ref()?.network()?;
        let vk = self.wallet_key.to_verification_key();
        Some(Address::new(
            NetworkId::from(network),
            Credential::from_key(Hash::<28>::new(vk)),
        ))
    }

    fn info(&self) -> Info {
        Info {
            keys: self
                .names
                .keys
                .iter()
                .map(|(name, key)| (name.clone(), key.to_verification_key().to_string()))
                .collect(),
            wallet_key: self.wallet_key.to_verification_key().to_string(),
            wallet_address: self.wallet_address().map(|a| a.to_string()),
        }
    }

    fn prune(&self, older_than_days: u64) -> Result<Pruned> {
        let mut s = self.session(Offline)?;
        let before = Duration::from_millis(now_ms())
            .saturating_sub(Duration::from_secs(older_than_days * 24 * 60 * 60));
        Ok(Pruned {
            dropped: s.prune_history(before),
        })
    }

    // ---- adaptors ---------------------------------------------------------

    /// `adaptor info`: the one named, or every named adaptor, asked afresh and cached. One
    /// named that fails is an error; of several, those that fail are listed, unless all do.
    async fn adaptor_info(&self, given: Option<&str>) -> Result<Infos> {
        let mut s = self.session(Offline)?;
        let named: Vec<(String, String)> = match given {
            Some(given) => {
                let (name, url) = self.names.adaptor(Some(given))?;
                vec![(name.clone(), url.clone())]
            }
            None => self.names.adaptors.clone().into_iter().collect(),
        };
        let mut infos = Infos {
            adaptors: BTreeMap::new(),
            unreachable: BTreeMap::new(),
        };
        for (name, url) in named {
            match s.sync_info(&name).await {
                Ok(info) => {
                    infos.adaptors.insert(name, AdaptorInfo { url, info });
                }
                Err(e) => {
                    let e = Error::lib(e, Some(&name), None);
                    if given.is_some() {
                        return Err(e);
                    }
                    infos.unreachable.insert(name, why(&e));
                }
            }
        }
        if infos.adaptors.is_empty() && !infos.unreachable.is_empty() {
            let all: Vec<String> = infos
                .unreachable
                .iter()
                .map(|(name, why)| format!("{name}: {why}"))
                .collect();
            return Err(anyhow!("no adaptor answered ({})", all.join("; ")).into());
        }
        Ok(infos)
    }

    // ---- L1 ---------------------------------------------------------------

    async fn l1(&self, cmd: &L1Cmd) -> Result<Output> {
        // A choice that can't be made fails before the chain is dialled.
        if let L1Cmd::Open { key, adaptor, .. } = cmd {
            self.names.key(key.key.as_deref())?;
            self.names.adaptor(adaptor.adaptor.as_deref())?;
        }
        // Dropping from the queue reads no chain.
        if let L1Cmd::Unqueue { channel, all, txid } = cmd {
            let mut s = self.session(Offline)?;
            return out(self.unqueue(&mut s, channel.channel.as_ref(), *all, txid.as_ref())?);
        }
        let cardano = self
            .cardano
            .as_ref()
            .ok_or_else(|| Error::chain(anyhow!("no `cardano` table in the config")))?;
        let mut s = self.session(cardano.connect().await.map_err(Error::chain)?)?;
        if let Some(host) = &self.ref_script_host {
            s.set_host_address(host.clone());
        }
        let (channel, intent) = match cmd {
            L1Cmd::Open {
                key,
                tag,
                adaptor,
                amount,
            } => {
                let (_, key) = self.names.key(key.key.as_deref())?;
                let (name, _) = self.names.adaptor(adaptor.adaptor.as_deref())?;
                let vk = VerifyingKey::from(key.to_verification_key());
                let keytag = Keytag::new(&vk, tag);
                s.queue_open(name, &keytag, *amount)
                    .await
                    .map_err(|e| Error::lib(e, Some(name), Some(&resolve::tag_label(tag))))?;
                let mut channel = self.channel_ref(&s, &keytag);
                channel.adaptor = name.to_string();
                return out(output::Queued {
                    queued: QueueEntry {
                        channel,
                        step: "open",
                        amount: Some(*amount),
                    },
                });
            }
            L1Cmd::Add { channel, amount } => (channel, Intent::Add(*amount)),
            L1Cmd::Close { channel } => (channel, Intent::Close),
            L1Cmd::Elapse { channel } => (channel, Intent::Elapse),
            L1Cmd::End { channel } => (channel, Intent::End),
            L1Cmd::Expire { channel } => (channel, Intent::Expire),
            L1Cmd::Queue => {
                // A scan settles what has landed.
                s.sync_l1().await.map_err(Error::chain)?;
                return out(self.queue_view(&s));
            }
            L1Cmd::Submit => return out(self.submit(&mut s).await?),
            L1Cmd::Unqueue { .. } => unreachable!("run above, offline"),
        };
        let keytag = self.channel_l1(&mut s, channel.channel.as_ref()).await?;
        if let Err(e) = s.queue_step(&keytag, intent).await {
            return Err(self.step_error(&s, e));
        }
        out(output::Queued {
            queued: self.entry(&s, &keytag, intent),
        })
    }

    /// A queued step, as outputs show it.
    fn entry<C: CardanoConnector>(
        &self,
        s: &Kept<C>,
        keytag: &Keytag,
        intent: Intent,
    ) -> QueueEntry {
        QueueEntry {
            channel: self.channel_ref(s, keytag),
            step: intent.label(),
            amount: match intent {
                Intent::Add(amount) => Some(amount),
                _ => None,
            },
        }
    }

    /// A queued open, as outputs show it: its adaptor named from the open (the cache has no
    /// snapshot of it until it is submitted).
    fn open_entry<C: CardanoConnector>(
        &self,
        s: &Kept<C>,
        keytag: &Keytag,
        open: &Open,
    ) -> QueueEntry {
        let mut channel = self.channel_ref(s, keytag);
        channel.adaptor = self.names.adaptor_or_url(&open.adaptor).to_string();
        QueueEntry {
            channel,
            step: "open",
            amount: Some(open.amount),
        }
    }

    fn queue_view<C: CardanoConnector>(&self, s: &Kept<C>) -> QueueView {
        let q = s.queued();
        let carried = |steps: &BTreeMap<Keytag, Intent>, opens: &BTreeMap<Keytag, Open>| {
            steps
                .iter()
                .map(|(k, i)| self.entry(s, k, *i))
                .chain(opens.iter().map(|(k, o)| self.open_entry(s, k, o)))
                .collect::<Vec<_>>()
        };
        QueueView {
            queued: carried(&q.steps, &q.opens),
            in_flight: q
                .in_flight
                .iter()
                .map(|tx| InFlightTx {
                    txid: tx.txid.to_string(),
                    carried: carried(&tx.steps, &tx.opens),
                })
                .collect(),
        }
    }

    /// `l1 unqueue`: by channel (its keytag prefix or tag, among what's queued), all, or an
    /// in-flight txid.
    fn unqueue<C: CardanoConnector>(
        &self,
        s: &mut Kept<C>,
        given: Option<&ChannelSel>,
        all: bool,
        txid: Option<&Hash<32>>,
    ) -> Result<Unqueued> {
        let before = self.queue_view(s);
        if all {
            s.unqueue_all();
            return Ok(Unqueued {
                dropped: before.queued,
                forgot: before.in_flight.into_iter().map(|tx| tx.txid).collect(),
            });
        }
        if let Some(txid) = txid {
            if !s.forget(txid) {
                return Err(anyhow!("no tx {txid} is in flight").into());
            }
            return Ok(Unqueued {
                dropped: vec![],
                forgot: vec![txid.to_string()],
            });
        }
        let queued: Vec<Keytag> = s
            .queued()
            .steps
            .keys()
            .chain(s.queued().opens.keys())
            .cloned()
            .collect();
        let matching: Vec<&Keytag> = queued
            .iter()
            .filter(|k| given.is_none_or(|sel| sel.matches(k)))
            .collect();
        let keytag = match matching.as_slice() {
            [one] => (*one).clone(),
            [] => return Err(anyhow!("nothing queued matches").into()),
            many => {
                let tags: Vec<String> = many
                    .iter()
                    .map(|k| resolve::tag_label(&k.split().1))
                    .collect();
                return Err(anyhow!(
                    "{} queued channels match: {}; name one with --channel",
                    many.len(),
                    tags.join(", ")
                )
                .into());
            }
        };
        let dropped = before
            .queued
            .into_iter()
            .filter(|e| e.channel.keytag == keytag.to_string())
            .collect();
        s.unqueue(&keytag);
        Ok(Unqueued {
            dropped,
            forgot: vec![],
        })
    }

    /// `l1 submit`: pick what's queued, show it, ask (unless `-y`), build, sign, submit.
    async fn submit<C: CardanoConnector>(&self, s: &mut Kept<C>) -> Result<Submitted> {
        // A scan settles what has landed, so its channels can be picked again.
        s.sync_l1().await.map_err(Error::chain)?;
        let picked = s.pick_queued().await?;
        let carried: Vec<QueueEntry> = picked
            .steps
            .iter()
            .map(|(k, i)| self.entry(s, k, *i))
            .chain(picked.opens.iter().map(|(k, o)| self.open_entry(s, k, o)))
            .collect();
        let kept: Vec<output::Held> = picked
            .kept
            .iter()
            .map(|h| output::Held {
                channel: self.channel_ref(s, &h.keytag),
                step: h.what,
                why: h.why.clone(),
            })
            .collect();
        let preview = Preview {
            send: &carried,
            kept: &kept,
        };
        if !self.yes && !prompt::ask(&preview, "Sign and submit?")? {
            return Err(Error::Declined("submitted"));
        }
        let submission = s.submit_queued(picked).await?;
        Ok(Submitted {
            txid: submission.txid.to_string(),
            channels: submission
                .keytags
                .iter()
                .map(|keytag| self.channel_ref(s, keytag))
                .collect(),
            carried,
            kept,
        })
    }

    /// A failure to queue a step: the channel's, typed, if its stage can't take it.
    fn step_error<C: CardanoConnector>(&self, s: &Kept<C>, e: anyhow::Error) -> Error {
        match e.downcast_ref::<StageError>() {
            Some(StageError::Refused {
                keytag,
                intent,
                stage,
                can,
            }) => {
                let now = now_ms();
                Error::Step {
                    tag: self.channel_ref(s, keytag).tag,
                    step: intent.label(),
                    stage: stage.clone(),
                    can: can.iter().map(|c| can_text(c, now)).collect(),
                }
            }
            _ => Error::from(e),
        }
    }

    // ---- L2 ---------------------------------------------------------------

    async fn l2(&self, cmd: &L2Cmd) -> Result<Output> {
        let mut s = self.session(Offline)?;
        let given = match cmd {
            L2Cmd::Squash { channel } => channel,
            #[cfg(feature = "cln")]
            L2Cmd::Cln { channel, .. } => channel,
            #[cfg(feature = "bln")]
            L2Cmd::Bln { channel, .. } => channel,
        };
        let keytag = self.channel(&s, given.channel.as_ref())?;
        let adaptor = s.serving(&keytag).await?;
        let channel = self.channel_ref(&s, &keytag);
        let on = On {
            keytag,
            adaptor,
            tag: channel.tag.clone(),
        };

        // Each rail: what we ask, what is sent, and a check just before committing.
        type Check = Box<dyn FnOnce() -> anyhow::Result<()>>;
        let (ask, payment, check): (Ask, Payment, Check) = match cmd {
            L2Cmd::Squash { .. } => {
                return out(Squashed {
                    squash: self.squash(&mut s, &on).await?,
                    channel,
                });
            }

            #[cfg(feature = "cln")]
            L2Cmd::Cln { payee, amount, .. } => {
                use konduit_client::rail::cln;
                // The invoice comes from the payee, not from the adaptor.
                let invoice = cln::request_invoice(&client_json(payee.clone()), *amount)
                    .await
                    .map_err(|e| Error::Payee {
                        url: payee.clone(),
                        cause: Cause(e),
                    })?;
                let ask = Ask::Cln {
                    payee: payee.clone(),
                    payee_key: invoice.payee.to_string(),
                    amount: invoice.amount,
                };
                let payment = Payment {
                    rail: cln::RAIL,
                    amount: invoice.amount,
                    lock: invoice.lock,
                    quote: cln::quote_instruction(invoice.payee)?,
                    commit: cln::commit_instruction(invoice.payee, invoice.amount)?,
                };
                (
                    ask,
                    payment,
                    Box::new(move || cln::ensure_unexpired(&invoice)),
                )
            }

            #[cfg(feature = "bln")]
            L2Cmd::Bln {
                invoice, amount, ..
            } => {
                use konduit_client::rail::bln;
                let ask = Ask::Bln {
                    invoice_msat: invoice.parsed.amount_msat,
                    amount: *amount,
                };
                let payment = Payment {
                    rail: bln::RAIL,
                    amount: *amount,
                    lock: konduit_core::Lock(invoice.parsed.payment_hash),
                    quote: bln::quote_instruction(invoice.text.clone())?,
                    commit: bln::commit_instruction(invoice.text.clone())?,
                };
                (ask, payment, Box::new(|| Ok(())))
            }
        };
        let (quote, outcome, squash) = self.pay(&mut s, &on, &ask, payment, check).await?;
        out(Paid {
            channel,
            ask,
            quote,
            outcome,
            squash,
        })
    }

    /// A payment on any rail: squash first if `-y` or the policy says so (otherwise an adaptor
    /// that needs one refuses the quote, saying so), quote, agree, `check` (the invoice is still
    /// good, after however long the prompt took), commit, then settle.
    async fn pay(
        &self,
        s: &mut Kept<Offline>,
        on: &On,
        ask: &Ask,
        payment: Payment,
        check: impl FnOnce() -> anyhow::Result<()>,
    ) -> Result<(quote::Response, commit::Response, SquashOutcome)> {
        if self.yes || self.policy.squash() == Verdict::Accept {
            self.squash(s, on).await?;
        }
        let quote = s
            .quote(&on.keytag, payment.rail, payment.amount, payment.quote)
            .await
            .map_err(|e| on.fail(e))?;
        self.agree(&on.adaptor, ask, &quote)?;
        check()?;
        let outcome = s
            .commit(
                &on.keytag,
                payment.rail,
                payment.lock,
                &quote,
                payment.commit,
            )
            .await
            .map_err(|e| on.fail(e))?;
        let squash = self.settle(s, on).await?;
        Ok((quote, outcome, squash))
    }

    /// Whether to pay `quote`: `-y` or the policy says yes, or the user does.
    fn agree(&self, adaptor: &str, ask: &Ask, quote: &quote::Response) -> Result<()> {
        if self.yes || self.policy.pay(quote) == Verdict::Accept {
            return Ok(());
        }
        let question = format!("Pay {}?", output::ada(quote.amount));
        if prompt::ask(
            &Offer {
                adaptor,
                ask,
                quote,
            },
            &question,
        )? {
            Ok(())
        } else {
            Err(Error::Declined("paid"))
        }
    }

    /// `l2 squash`: sends the null squash (changing nothing if the adaptor holds a later one),
    /// then signs what the adaptor proposes, if anything, as [`Self::confirm_squash`] allows.
    /// What was signed, either, is the outcome.
    async fn squash(&self, s: &mut Kept<Offline>, on: &On) -> Result<SquashOutcome> {
        let (status, null) = s.null_squash(&on.keytag).await.map_err(|e| on.fail(e))?;
        let and_confirm = self.confirm_squash(&on.adaptor, &status)?;
        let signed = s
            .apply_squash(&on.keytag, status, and_confirm)
            .await
            .map_err(|e| on.fail(e))?;
        Ok(match signed {
            SquashOutcome::Unchanged => null,
            signed => signed,
        })
    }

    /// Whether to sign the squash `status` proposes: nothing to sign is no; `-y`, the policy or the user
    /// says yes; a no is [`Error::Declined`].
    fn confirm_squash(&self, adaptor: &str, status: &squash::Response) -> Result<bool> {
        let squash::Response::Incomplete(proposal) = status else {
            return Ok(false);
        };
        if !l2::needs_squash(status) {
            return Ok(false);
        }
        if self.yes
            || self.policy.squash() == Verdict::Accept
            || prompt::ask(&SquashOffer::new(adaptor, proposal), "Sign squash?")?
        {
            Ok(true)
        } else {
            Err(Error::Declined("signed"))
        }
    }

    /// Squashes what the adaptor now holds for us, asking first if there is something to
    /// sign. A pending payment's secret arrives this way, as an unlocked cheque.
    async fn settle(&self, s: &mut Kept<Offline>, on: &On) -> Result<SquashOutcome> {
        let status = s.squash_status(&on.keytag).await.map_err(|e| on.fail(e))?;
        let and_confirm = self.confirm_squash(&on.adaptor, &status)?;
        s.apply_squash(&on.keytag, status, and_confirm)
            .await
            .map_err(|e| on.fail(e))
    }

    // ---- status -----------------------------------------------------------

    /// `status`: syncs with the chain (if it can be asked: else the cache stands in) and with
    /// every named adaptor, then reports. Signs and submits nothing.
    async fn status(&self) -> Result<status::Status> {
        let connected = match &self.cardano {
            None => Err("no `cardano` table in the config".to_string()),
            Some(cardano) => cardano.connect().await.map_err(|e| Cause(e).to_string()),
        };
        match connected {
            Ok(connector) => {
                let vk = self.wallet_key.to_verification_key();
                let payment = Credential::from_key(Hash::<28>::new(vk));
                let (lovelace, error) = match connector.utxos_at(&payment, None).await {
                    Ok(utxos) => (
                        Some(utxos.values().map(|o| o.value().lovelace()).sum()),
                        None,
                    ),
                    Err(e) => (None, Some(Cause(e).to_string())),
                };
                self.status_of(self.session(connector)?, None, lovelace, error)
                    .await
            }
            Err(why) => {
                self.status_of(self.session(Offline)?, Some(why), None, None)
                    .await
            }
        }
    }

    async fn status_of<C: CardanoConnector>(
        &self,
        mut s: Kept<C>,
        mut l1_error: Option<String>,
        lovelace: Option<u64>,
        wallet_error: Option<String>,
    ) -> Result<status::Status> {
        // Every named adaptor, asked afresh: which answer is part of the report.
        let mut adaptors = BTreeMap::new();
        for (name, url) in &self.names.adaptors {
            let error = s
                .sync_info(name)
                .await
                .err()
                .map(|e| why(&Error::lib(e, Some(name), None)));
            let adaptor = status::Adaptor {
                url: url.clone(),
                reachable: error.is_none(),
                error,
            };
            adaptors.insert(name.clone(), adaptor);
        }
        if l1_error.is_none()
            && let Err(e) = s.sync_l1().await
        {
            l1_error = Some(Cause(e).to_string());
        }

        let keytags: Vec<Keytag> = self.candidates(&s).into_iter().map(|c| c.keytag).collect();
        let now = now_ms();
        let mut channels = Vec::new();
        for keytag in keytags {
            let mut l2_error = None;
            let l2_status = match s.adaptor_of(&keytag) {
                Err(NoAdaptor::Several { .. }) => status::L2Status::AdaptorAmbiguous,
                Err(_) => status::L2Status::AdaptorUnknown,
                Ok(name) if !adaptors[&name].reachable => status::L2Status::AdaptorUnreachable,
                Ok(_) => match s.observe_l2(&keytag).await {
                    Ok(_) => status::L2Status::Fetched,
                    Err(e) => match adaptor::Error::of(&e) {
                        Some(adaptor::Error::NoChannel) => status::L2Status::NotSeen,
                        Some(adaptor::Error::NoReceipt) => status::L2Status::NoSquash,
                        _ => {
                            l2_error = Some(Cause(e).to_string());
                            status::L2Status::Failed
                        }
                    },
                },
            };
            let Some(snapshot) = s.cache().snapshot(&keytag).cloned() else {
                continue;
            };
            channels.push(status::Channel {
                at: self.channel_ref(&s, &keytag),
                l1: status::L1 {
                    stage: snapshot.l1.stage.label().to_string(),
                    amount: snapshot.l1.amount,
                },
                l2: snapshot.l2.as_ref().map(|l2| status::L2 {
                    squash_amount: l2.squash.amount(),
                    squash_index: l2.squash.index(),
                    held: l2.held,
                    spendable: snapshot.spendable(),
                    seen_at_ms: u64::from(l2.seen_at),
                }),
                l2_status,
                l2_error,
                step: status::step(
                    &snapshot.l1.stage,
                    Duration::from_millis(now),
                    self.l1_tuning.window,
                ),
            });
        }

        Ok(status::Status {
            wallet: status::Wallet {
                address: self.wallet_address().map(|a| a.to_string()),
                lovelace,
                error: wallet_error,
            },
            adaptors,
            l1_source: if l1_error.is_none() {
                status::Source::Chain
            } else {
                status::Source::Cache
            },
            l1_error,
            channels,
        })
    }
}

/// One thing a channel can do, as an error lists it: `elapse after <when>`, or the step.
fn can_text(can: &Can, now_ms: u64) -> String {
    match can {
        Can::Add => "add".into(),
        Can::Close => "close".into(),
        Can::Elapse { after } => {
            format!("elapse after {}", output::when(u64::from(*after), now_ms))
        }
        Can::End => "end".into(),
        Can::Expire => "expire".into(),
        other => format!("{other:?}").to_lowercase(),
    }
}

/// The channel an L2 command acts on, and how its failures are named: by its adaptor and tag.
struct On {
    keytag: Keytag,
    adaptor: String,
    tag: String,
}

impl On {
    /// A library failure: the adaptor's, if it was the adaptor's, else as it came.
    fn fail(&self, e: anyhow::Error) -> Error {
        Error::lib(e, Some(&self.adaptor), Some(&self.tag))
    }
}

/// What a payment sends, rail by rail: the amount quoted, the cheque's lock, and the rail's
/// quote and commit instructions.
struct Payment {
    rail: &'static str,
    amount: u64,
    lock: konduit_core::Lock,
    quote: Vec<u8>,
    commit: Vec<u8>,
}

/// A command's typed result, ready to render.
fn out(value: impl serde::Serialize) -> Result<Output> {
    Ok(Output::of(value)?)
}
