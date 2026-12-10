//! How a consumer reaches the world: the chain, the wallet, adaptors over http, where the
//! stubs' changes are saved, and the user, asked to confirm. Part of a [`crate::Ctx`].
//!
//! The chain and the wallet are optional: what needs neither (paying on a cached channel,
//! asking an adaptor, the queue's own edits) runs without them, and what needs them says so.
//!
//! The steps [`crate::Ctx`]'s operations share are here, on the parts: each reaches out, then
//! records what it learned in the [`State`].

use crate::{
    Adaptor, Error,
    adaptor::Error as AdaptorError,
    cache::{Info, L1Snapshot, Snapshot},
    config::{Config, NoAdaptor},
    confirm::{self, Confirm, Offer},
    core::{Duration, Hash, Lock, SquashBody},
    history::{Event, StageKind, TxKind, Via},
    l1, l2,
    policy::Consent,
    state::State,
    stubs::{Save, StubChange},
    view::{Kept, Preview, Step, Submitted, tag_label},
};
use cardano_connector::CardanoConnector;
use cardano_wallet::Wallet;
use http_client::{Transport, codec};
use konduit_core::{Keytag, VerifyingKey};
use konduit_l2_dto::{commit, info, quote, squash};
use konduit_tx2::{Queue, Ref, queue::BuildError};
use std::collections::{BTreeMap, BTreeSet};

/// How to reach an adaptor, given its url.
pub type Http<T> = Box<dyn Fn(&str) -> http_client::Client<T, codec::Json>>;

pub struct Io<C, W, T: Transport, A> {
    pub chain: Option<C>,
    /// Who pays for transactions: fuel, collateral, change, submission. Not the keyring: the
    /// key that owns a channel need not be the one that pays for stepping it.
    pub wallet: Option<W>,
    pub http: Http<T>,
    /// Where each change to the stubs is saved, before it's applied.
    pub save: Save,
    /// Asks the user what the policy doesn't settle.
    pub confirm: A,
}

impl<C, W, T, A> Io<C, W, T, A>
where
    C: CardanoConnector,
    W: Wallet,
    T: Transport,
{
    /// No chain, no wallet.
    pub fn new(
        http: impl Fn(&str) -> http_client::Client<T, codec::Json> + 'static,
        save: Save,
        confirm: A,
    ) -> Self {
        Self {
            chain: None,
            wallet: None,
            http: Box::new(http),
            save,
            confirm,
        }
    }

    pub fn l1(&self, tuning: &l1::Tuning) -> Result<l1::Client<'_, C>, l1::Error> {
        let chain = self.chain.as_ref().ok_or(l1::Error::NoChain)?;
        Ok(l1::Client::with_tuning(chain, tuning.clone()))
    }

    pub fn wallet(&self) -> Result<&W, l1::Error> {
        self.wallet.as_ref().ok_or(l1::Error::NoWallet)
    }

    /// Asks the named adaptor who it is and on what terms, and caches the answer.
    pub async fn sync_info(
        &self,
        config: &Config,
        state: &mut State,
        name: &str,
    ) -> Result<info::Response, Error> {
        let url = config.url(name)?;
        let info = Adaptor::new((self.http)(&url), None)
            .await
            .map_err(|e| Error::adaptor_said(e, name, None))?
            .info()
            .clone();
        state.cache.insert_info(
            &url,
            Info {
                fetched_at: l2::now(),
                response: info.clone(),
            },
        );
        Ok(info)
    }

    /// Scans the chain for our channels (those of any key on the keyring), overwriting their
    /// snapshots, and asks every named adaptor not heard from yet who it is (so each channel's
    /// adaptor can be told by its key). One that can't be reached is left for `status` to tell.
    pub async fn sync_l1(&self, config: &Config, state: &mut State) -> Result<(), Error> {
        if config.keyring.is_empty() {
            return Err(l1::Error::EmptyKeyring.into());
        }
        self.sync_unheard(config, state).await;

        let keyring = &config.keyring;
        let channels: Vec<_> = self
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

    /// Asks every named adaptor not heard from yet who it is; returns those that didn't answer.
    pub async fn sync_unheard(&self, config: &Config, state: &mut State) -> Vec<String> {
        let mut unreachable = Vec::new();
        for (name, url) in &config.adaptors {
            if state.cache.info(url).is_none() && self.sync_info(config, state, name).await.is_err()
            {
                unreachable.push(name.clone());
            }
        }
        unreachable
    }

    /// The L1 queue over the chain as it is now: what was saved, restored, and what has landed
    /// settled. The validator is looked for at the host address, or `url`'s if none is set.
    pub async fn queue(
        &self,
        config: &Config,
        state: &mut State,
        url: Option<&str>,
    ) -> Result<Queue, Error> {
        let host_address = config.host_address(&state.cache, url)?;
        let mut queue = self
            .l1(&config.l1_tuning)?
            .queue(self.wallet()?, None, &host_address)
            .await?;
        let keyring = &config.keyring;
        queue.keep_if(|channel| {
            let constants = channel.constants();
            keyring.has(&constants.add_vkey) || keyring.has(&constants.sub_vkey)
        });
        queue.restore(state.queue.clone());
        queue.settle();
        state.queue = queue.save();
        Ok(queue)
    }

    /// The name of the adaptor serving `keytag`. If what's cached doesn't tell one adaptor,
    /// the named adaptors not heard from yet are asked first.
    pub async fn serving(
        &self,
        config: &Config,
        state: &mut State,
        keytag: &Keytag,
    ) -> Result<String, Error> {
        Ok(match config.adaptor_of(&state.cache, keytag) {
            Err(NoAdaptor::Missing { .. }) => {
                let unreachable = self.sync_unheard(config, state).await;
                config
                    .adaptor_of(&state.cache, keytag)
                    .map_err(|e| match e {
                        NoAdaptor::Missing { keytag, key, .. } => NoAdaptor::Missing {
                            keytag,
                            key,
                            unreachable,
                        },
                        e => e,
                    })?
            }
            other => other?,
        })
    }

    /// The adaptor serving `keytag`, from its cached `/info` (nothing asked), speaking as that
    /// channel; and its name.
    pub async fn adaptor_for(
        &self,
        config: &Config,
        state: &mut State,
        keytag: &Keytag,
    ) -> Result<(Adaptor<T>, String), Error> {
        let name = self.serving(config, state, keytag).await?;
        let url = config.url(&name)?;
        let info = state
            .cache
            .info(&url)
            .expect("an adaptor serves a channel by its cached info")
            .response
            .clone();
        Ok((
            Adaptor::with_info((self.http)(&url), info, Some(keytag)),
            name,
        ))
    }

    /// Where the inbound leg stands; what it shows held is recorded in the snapshot.
    pub async fn squash_status(
        &self,
        config: &Config,
        state: &mut State,
        keytag: &Keytag,
    ) -> Result<squash::Response, Error> {
        let (adaptor, name) = self.adaptor_for(config, state, keytag).await?;
        let signer = config.keyring.signer(&keytag.split().0)?;
        let status = l2::Client::new(&adaptor, &signer)
            .squash_status()
            .await
            .map_err(|e| Error::l2(e, &name, Some(&on(keytag))))?;
        if let Some(standing) = l2::Standing::from_status(&status) {
            state.record_l2(keytag, &standing);
        }
        Ok(status)
    }

    pub async fn quote(
        &self,
        config: &Config,
        state: &mut State,
        keytag: &Keytag,
        rail: &str,
        amount: u64,
        instruction: Vec<u8>,
    ) -> Result<quote::Response, Error> {
        let (adaptor, name) = self.adaptor_for(config, state, keytag).await?;
        let signer = config.keyring.signer(&keytag.split().0)?;
        l2::Client::new(&adaptor, &signer)
            .quote(rail, amount, instruction)
            .await
            .map_err(|e| Error::l2(e, &name, Some(&on(keytag))))
    }

    /// Commits `quote`. Refused if `lock` was already signed for another cheque; the same
    /// cheque may be signed again. The stub is on record before the cheque leaves.
    #[allow(clippy::too_many_arguments)]
    pub async fn commit(
        &mut self,
        config: &Config,
        state: &mut State,
        keytag: &Keytag,
        rail: &str,
        lock: Lock,
        quote: &quote::Response,
        instruction: Vec<u8>,
    ) -> Result<commit::Response, Error> {
        let (adaptor, name) = self.adaptor_for(config, state, keytag).await?;
        let fail = |error| Error::adaptor_said(error, &name, Some(&on(keytag)));
        let signer = config.keyring.signer(&keytag.split().0)?;
        let outcome = l2::Client::new(&adaptor, &signer)
            .commit(
                &mut state.stubs,
                &mut self.save,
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
            Err(l2::Error::Adaptor(error)) => match &error {
                // Only the adaptor saying no (4xx) means nothing went out.
                AdaptorError::Refused(refusal) if refusal.status < 500 => {
                    state.log(Event::Failed {
                        keytag: keytag.clone(),
                        lock,
                        slug: refusal.slug.clone(),
                    });
                    return Err(fail(error));
                }
                AdaptorError::NoChannel
                | AdaptorError::NoReceipt
                | AdaptorError::Request(_)
                | AdaptorError::QuoteFailed(_) => return Err(fail(error)),
                AdaptorError::Rejected { status, .. } if status.starts_with('4') => {
                    return Err(fail(error));
                }
                // The cheque went out and no answer says it failed (timed out, link dropped,
                // 5xx, unreadable): it may still be paid. Pending, and a squash will tell.
                _ => {
                    tracing::warn!(lock = %lock, cause = %error, "l2.commit_unanswered");
                    commit::Response::Pending
                }
            },
            // Not from sending: the stubs or the signer refused first.
            Err(e) => return Err(Error::l2(e, &name, Some(&on(keytag)))),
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

    /// Picks what's queued into a tx, as of now: the queue holding it, and what goes in and
    /// what stays queued and why. Fails if nothing can go in.
    pub async fn pick(
        &self,
        config: &Config,
        state: &mut State,
    ) -> Result<(Queue, Preview), Error> {
        if state.queue.staged.is_empty() {
            return Err(l1::Error::NothingQueued.into());
        }
        let url = staged_url(config, state);
        let mut queue = self.queue(config, state, url.as_deref()).await?;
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
            Err(BuildError::Empty) => {
                // Every one only waiting for its time: say when the first can go.
                let now = l2::now();
                let early: Vec<(Keytag, &'static str, Duration)> = kept
                    .iter()
                    .filter_map(|k| {
                        let Step::Want(want) = &k.entry.step else {
                            return None;
                        };
                        let keytag = &k.entry.channel.keytag;
                        let input = queue.resolve(&Ref::ByKeytag(keytag.clone()))?;
                        let channel = queue.channels().get(&input)?;
                        let can = l1::consumer_can(channel.stage(), channel.amount());
                        let (step, from) = l1::first_possible(want, &can, config.l1_tuning.window)?;
                        (from > now).then(|| (keytag.clone(), step, from))
                    })
                    .collect();
                if early.len() == kept.len()
                    && let Some((keytag, step, from)) =
                        early.into_iter().min_by_key(|(_, _, from)| *from)
                {
                    return Err(l1::Error::TooEarly { keytag, step, from }.into());
                }
                return Err(l1::Error::NothingPickable { kept }.into());
            }
            Err(e) => return Err(e.into()),
        }
        let send = config.entries(&state.cache, queue.picked());
        Ok((queue, Preview { send, kept }))
    }

    /// Builds what `queue` has picked, signs it (wallet, and every keyring key it needs) and
    /// submits it. It stays in flight until a look at the chain shows it landed.
    pub async fn send(
        &self,
        config: &Config,
        state: &mut State,
        mut queue: Queue,
        preview: Preview,
    ) -> Result<Submitted, Error> {
        let keytags: Vec<Keytag> = queue.picked().keytags().collect();
        let signers = queue.picked_signers();
        let wallet = self.wallet()?;
        let (mut tx, wallet_vk) = self
            .l1(&config.l1_tuning)?
            .build(&mut queue, wallet)
            .await?;
        for signer in signers.into_iter().filter(|s| s != &wallet_vk) {
            let key = VerifyingKey::from(signer);
            let signature = config.keyring.sign(&key, tx.id().as_ref()).await?;
            tx.add_witness(signer, cardano_sdk::Signature::from(signature));
        }
        let txid = wallet.submit(&tx).await.map_err(Error::wallet)?;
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
}

impl<C, W, T, A> Io<C, W, T, A>
where
    C: CardanoConnector,
    W: Wallet,
    T: Transport,
    A: Confirm,
{
    /// Squashes: asks where the channel stands (or, `null_first`, sends the null squash, which
    /// an adaptor needs before it takes a quote, and changes nothing once it holds a later
    /// one), then signs what the adaptor proposes, if there is something to sign and the policy
    /// or the user agrees (a no is [`confirm::Declined`]), accepting only unlocked cheques the
    /// stubs show we signed. A pending payment's secret arrives this way, as an unlocked
    /// cheque. What was signed: the squash and the cheques it took in (a first null squash is
    /// `Squashed` at 0, 0), or nothing.
    pub async fn squash(
        &mut self,
        config: &Config,
        state: &mut State,
        keytag: &Keytag,
        null_first: bool,
    ) -> Result<l2::SquashOutcome, Error> {
        let (status, null) = if null_first {
            let known = state.cache.snapshot(keytag).is_some_and(|s| s.l2.is_some());
            let (adaptor, name) = self.adaptor_for(config, state, keytag).await?;
            let signer = config.keyring.signer(&keytag.split().0)?;
            let status = l2::Client::new(&adaptor, &signer)
                .squash(SquashBody::default())
                .await
                .map_err(|e| Error::l2(e, &name, Some(&on(keytag))))?;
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
                self.squash_status(config, state, keytag).await?,
                l2::SquashOutcome::Unchanged,
            )
        };
        let sign = match &status {
            squash::Response::Incomplete(proposal) if l2::needs_squash(&status) => {
                let name = self.serving(config, state, keytag).await?;
                let accepted = config.policy.squash == Consent::Auto;
                confirm::agree(&self.confirm, accepted, Offer::squash(&name, proposal)).await?;
                true
            }
            _ => false,
        };

        let now = l2::now();
        state.stubs.commit(StubChange::Gc { now }, &mut self.save)?;
        state.note_timeouts();
        let (adaptor, name) = self.adaptor_for(config, state, keytag).await?;
        let signer = config.keyring.signer(&keytag.split().0)?;
        let l2::Synced {
            squashed,
            signed,
            standing,
        } = l2::Client::new(&adaptor, &signer)
            .sync_tracked(status, sign, &state.stubs)
            .await
            .map_err(|e| Error::l2(e, &name, Some(&on(keytag))))?;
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

/// The channel `keytag`, as errors name it: by its tag.
fn on(keytag: &Keytag) -> String {
    tag_label(&keytag.split().1)
}

/// The url of the adaptor serving the first staged channel that has one.
pub fn staged_url(config: &Config, state: &State) -> Option<String> {
    state
        .queue
        .staged
        .keytags()
        .find_map(|k| config.url_of(&state.cache, &k))
}
