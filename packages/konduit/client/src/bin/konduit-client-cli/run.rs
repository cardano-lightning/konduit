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
        self, AdaptorInfo, Ask, Info, Infos, Offer, Output, Paid, Pruned, SquashOffer, Squashed,
    },
    policy::{Policy, Verdict},
    prompt,
    resolve::{self, Candidate, Known, Opening, Resolver},
    state::{self, StateCmd},
    status, store,
};
use anyhow::anyhow;
use cardano_connector::CardanoConnector;
use cardano_sdk::{Address, Credential, Hash, NetworkId, SigningKey, address::kind::Shelley};
use cardano_wallet::Embedded;
use konduit_client::{
    adaptor,
    cache::Cache,
    history::History,
    keyring::Keyring,
    l1::{Intent, StageError, consumer_can},
    l2::{self, SquashOutcome},
    session::{NoAdaptor, Session, Unqueue},
    stubs::Stubs,
    view::{Entry, Step, tag_label},
};
use konduit_core::{Duration, Keytag, VerifyingKey};
use konduit_l2_dto::{commit, quote, squash};
use konduit_tx2::{Saved, step::Can};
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

    /// A session over what's kept on disk. The stubs are recorded as they change, before
    /// whatever they guard goes ahead; the cache and history are saved when it is dropped.
    fn session<C: CardanoConnector>(&self, connector: C) -> Result<Kept<C>> {
        let mut keyring = Keyring::new();
        for (name, key) in &self.names.keys {
            keyring.add_named(name, key.clone());
        }
        let (cache, cache_file) = Snapshot::load::<Cache>(&self.state.cache, true)?;
        let (history, history_file) = Snapshot::load::<History>(&self.state.history, true)?;
        // The queue is the user's intent: one that won't decode is refused, not dropped.
        let (saved, queue_file) = Snapshot::load::<Saved>(&self.state.queue, false)?;

        // One connector, shared: the session reads the chain through it, and the wallet
        // submits through it.
        let connector = Arc::new(connector);
        let wallet = Embedded::with_key(connector.clone(), self.wallet_key.clone(), None);
        let mut session = Session::new(
            self.names.adaptors.clone(),
            cache,
            store::open(self.state.stubs.clone(), Stubs::default, Stubs::apply)?,
            keyring,
            wallet,
            connector,
            |url| client_json(url.to_string()),
        )
        .with_history(history)
        .with_saved(saved);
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
                at: s.channel_ref(keytag),
                keytag: keytag.clone(),
                stage: snapshot.l1.stage.label().to_string(),
            })
            .collect()
    }

    /// What's on the queue: sent (with their tx), then queued.
    fn on_queue<C: CardanoConnector>(&self, s: &Kept<C>) -> Vec<(Entry, Option<String>)> {
        let view = s.queue_view();
        let sent = view.in_flight.into_iter().flat_map(|sent| {
            let txid = sent.txid;
            sent.carried
                .into_iter()
                .map(move |e| (e, Some(txid.clone())))
        });
        let queued = view.queued.into_iter().map(|e| (e, None));
        sent.chain(queued).collect()
    }

    /// The opens not on chain yet: sent (with their tx), then queued.
    fn opening<C: CardanoConnector>(&self, s: &Kept<C>) -> Vec<Opening> {
        self.on_queue(s)
            .into_iter()
            .filter(|(e, _)| matches!(e.step, Step::Open { .. }))
            .map(|(e, txid)| Opening {
                keytag: e.channel.keytag,
                tag: e.channel.tag,
                txid,
            })
            .collect()
    }

    /// The channel `given` names among ours as cached, or why there's none.
    fn channel<C: CardanoConnector>(
        &self,
        s: &Kept<C>,
        given: Option<&ChannelSel>,
    ) -> std::result::Result<Keytag, resolve::Error> {
        let known = Known {
            channels: &self.candidates(s),
            opening: &self.opening(s),
            cached: self.cardano.is_none(),
        };
        resolve::channel(&known, given)
    }

    /// A session that reaches the chain, by the `[cardano]` table.
    async fn chain_session(&self) -> Result<Kept<cardano_connector_any::Connector>> {
        let cardano = self
            .cardano
            .as_ref()
            .ok_or_else(|| Error::chain(anyhow!("no `cardano` table in the config")))?;
        let mut s = self.session(cardano.connect().await.map_err(Error::chain)?)?;
        if let Some(host) = &self.ref_script_host {
            s.set_host_address(host.clone());
        }
        Ok(s)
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
            let which = match (all, txid) {
                (true, _) => Unqueue::All,
                (false, Some(txid)) => Unqueue::Tx(*txid),
                (false, None) => Unqueue::Channel(self.queued(&s, channel.channel.as_ref())?),
            };
            return out(s.unqueue(which)?);
        }
        let mut s = self.chain_session().await?;
        let (channel, intent) = match cmd {
            L1Cmd::Open {
                key,
                tag,
                adaptor,
                amount,
            } => {
                let (_, key) = self.names.key(key.key.as_deref())?;
                let (name, _) = self.names.adaptor(adaptor.adaptor.as_deref())?;
                let keytag = Keytag::new(&VerifyingKey::from(key.to_verification_key()), tag);
                let queued = s
                    .queue_open(name, &keytag, *amount)
                    .await
                    .map_err(|e| Error::lib(e, Some(name), Some(&tag_label(tag))))?;
                return out(output::Queued { queued });
            }
            L1Cmd::Add { channel, amount } => (channel, Intent::Add(*amount)),
            L1Cmd::Close { channel } => (channel, Intent::Close),
            L1Cmd::Elapse { channel } => (channel, Intent::Elapse),
            L1Cmd::End { channel } => (channel, Intent::End),
            L1Cmd::Expire { channel } => (channel, Intent::Expire),
            L1Cmd::Queue => return out(s.sync_queue().await.map_err(Error::chain)?),
            L1Cmd::Submit => {
                let picked = s.pick_queued().await?;
                if !self.yes && !prompt::ask(&picked.preview, "Sign and submit?")? {
                    return Err(Error::Declined("submitted"));
                }
                return out(s.submit_queued(picked).await?);
            }
            L1Cmd::Unqueue { .. } => unreachable!("run above, offline"),
        };
        let keytag = self.channel_l1(&mut s, channel.channel.as_ref()).await?;
        let queued = s
            .queue_step(&keytag, intent)
            .await
            .map_err(|e| self.step_error(&s, e))?;
        out(output::Queued { queued })
    }

    /// The queued channel `given` names; without one, the only one queued.
    fn queued<C: CardanoConnector>(
        &self,
        s: &Kept<C>,
        given: Option<&ChannelSel>,
    ) -> Result<Keytag> {
        let queued: Vec<Candidate> = s
            .queue_view()
            .queued
            .into_iter()
            .map(|e| Candidate {
                keytag: e.channel.keytag.clone(),
                at: e.channel,
                stage: "queued".to_string(),
            })
            .collect();
        match (given, queued.as_slice()) {
            (None, [one]) => Ok(one.keytag.clone()),
            _ => Ok(resolve::channel(
                &Known {
                    channels: &queued,
                    opening: &[],
                    cached: false,
                },
                given,
            )?),
        }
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
                    tag: s.channel_ref(keytag).tag,
                    step: intent.label(),
                    stage: stage.clone(),
                    can: can.iter().map(|c| can_text(c, now)).collect(),
                }
            }
            _ => Error::from(e),
        }
    }

    // ---- L2 ---------------------------------------------------------------

    /// An L2 command: on the cache, unless it shows no channel `--channel` names and a chain is
    /// configured; then on a session that reaches it, resolved as L1 commands are.
    async fn l2(&self, cmd: &L2Cmd) -> Result<Output> {
        let given = match cmd {
            L2Cmd::Squash { channel } => channel,
            #[cfg(feature = "cln")]
            L2Cmd::Cln { channel, .. } => channel,
            #[cfg(feature = "bln")]
            L2Cmd::Bln { channel, .. } => channel,
        };
        let given = given.channel.as_ref();
        let s = self.session(Offline)?;
        match self.channel(&s, given) {
            Err(resolve::Error::NoChannel { .. }) if self.cardano.is_some() => {
                // One session over the state files at a time: this one changed nothing.
                drop(s);
                let mut s = self.chain_session().await?;
                let keytag = self.channel_l1(&mut s, given).await?;
                self.l2_on(s, keytag, cmd).await
            }
            keytag => self.l2_on(s, keytag?, cmd).await,
        }
    }

    async fn l2_on<C: CardanoConnector>(
        &self,
        mut s: Kept<C>,
        keytag: Keytag,
        cmd: &L2Cmd,
    ) -> Result<Output> {
        let adaptor = s.serving(&keytag).await?;
        let channel = s.channel_ref(&keytag);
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
                    squash: self.squash(&mut s, &on, true).await?,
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
    async fn pay<C: CardanoConnector>(
        &self,
        s: &mut Kept<C>,
        on: &On,
        ask: &Ask,
        payment: Payment,
        check: impl FnOnce() -> anyhow::Result<()>,
    ) -> Result<(quote::Response, commit::Response, SquashOutcome)> {
        // A lock already paid, or on another channel, is refused before any squash or quote.
        if let Some(stub) = s.lock_used(&on.keytag, &payment.lock) {
            return Err(Error::LockUsed {
                on: s.channel_ref(&stub.keytag).tag,
                index: stub.index,
                squashed: s.is_squashed(&stub.keytag, stub.index),
            });
        }
        if self.yes || self.policy.squash() == Verdict::Accept {
            self.squash(s, on, true).await?;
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
        let squash = self.squash(s, on, false).await?;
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

    /// Squashes (`null_first`: sending the null squash first, as `l2 squash` and a payment's
    /// opening do), signing what the adaptor proposes only if there is something to sign and
    /// `-y`, the policy or the user says yes; a no is [`Error::Declined`]. A pending payment's
    /// secret arrives this way, as an unlocked cheque.
    async fn squash<C: CardanoConnector>(
        &self,
        s: &mut Kept<C>,
        on: &On,
        null_first: bool,
    ) -> Result<SquashOutcome> {
        let confirm = |status: &squash::Response| -> anyhow::Result<bool> {
            let squash::Response::Incomplete(proposal) = status else {
                return Ok(false);
            };
            if !l2::needs_squash(status) {
                return Ok(false);
            }
            if self.yes
                || self.policy.squash() == Verdict::Accept
                || prompt::ask(&SquashOffer::new(&on.adaptor, proposal), "Sign squash?")?
            {
                Ok(true)
            } else {
                Err(Error::Declined("signed").into())
            }
        };
        s.squash(&on.keytag, null_first, confirm)
            .await
            .map_err(|e| match e.downcast::<Error>() {
                Ok(e) => e,
                Err(e) => on.fail(e),
            })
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
        let mut channels = Vec::new();
        for keytag in keytags {
            let mut l2_error = None;
            let l2_status = match s.adaptor_of(&keytag) {
                Err(NoAdaptor::Several { .. }) => status::L2Status::AdaptorAmbiguous,
                Err(_) => status::L2Status::AdaptorUnknown,
                Ok(name) if !adaptors[&name].reachable => status::L2Status::AdaptorUnreachable,
                Ok(_) => match s.squash_status(&keytag).await {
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
                at: s.channel_ref(&keytag),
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
                can: consumer_can(&snapshot.l1.stage, snapshot.l1.amount),
                queued: None,
                in_flight: None,
            });
        }
        // What's queued and in flight, per channel; one not on chain yet is opening.
        for (entry, txid) in self.on_queue(&s) {
            let at = &entry.channel;
            let i = match channels.iter().position(|c| c.at.keytag == at.keytag) {
                Some(i) => i,
                None => {
                    channels.push(status::Channel {
                        at: at.clone(),
                        l1: None,
                        l2: None,
                        l2_status: None,
                        l2_error: None,
                        can: vec![],
                        queued: None,
                        in_flight: None,
                    });
                    channels.len() - 1
                }
            };
            match txid {
                Some(txid) => channels[i].in_flight = Some(txid),
                None => channels[i].queued = Some(entry.step),
            }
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
    let (step, after) = match can {
        Can::Add => ("add", None),
        Can::Close => ("close", None),
        Can::Elapse { after } => ("elapse", Some(after)),
        Can::Expire { after } => ("expire", Some(after)),
        Can::End { after } => ("end", after.as_ref()),
        other => return format!("{other:?}").to_lowercase(),
    };
    match after {
        Some(t) => format!("{step} after {}", output::when(u64::from(*t), now_ms)),
        None => step.into(),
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
