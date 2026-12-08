//! The rail's own state, its instruction, and its `impl Rail`.
//!
//! CLN is the Cardano Lightning Network, so this rail's hop is a konduit
//! channel and its peer is a konduit node: the rail is a konduit client
//! pointed downstream. Its instruction is written in konduit's own
//! addressing, and everything else — the channel, the cheque, the squash
//! — is the rail's own.
//!
//! Everything here is downstream of konduit's inbound verification. The
//! rail is handed `Constraints` — an amount, a relative timeout and a
//! lock — and owns what it does with them. It keeps no margin of its
//! own: what it charges is what the peer charges, passed through. Nor
//! does it hold a volatility buffer, since both sides of this hop are
//! ADA on Cardano's clock and there is nothing to diverge.

use std::{collections::BTreeMap, sync::Arc};

use crate::{
    Channel, Channels, Commits, Receipt, Signer, channel, channels,
    commits::{Claim, Commit},
    time::now,
};
use cln_dto::{commit::Request as CommitInstruction, quote::Request as QuoteInstruction};
use konduit_core::{
    ChequeBody, Duration, Lock, Secret, Squash, SquashBody, Verified, VerifyingKey,
};
use konduit_core::{Keytag, Tag};
use konduit_l2_dto::commit::Response as PayOutcome;
use konduit_rail::{Rail, Relative, commit, quote};

pub struct Ctx {
    channels: Channels,
    commits: Commits,
    signer: Signer,
    /// The peers this rail can reach. Which channel it pays each over is the chain's to say
    /// ([`Ctx::follow`]).
    known: Vec<channel::KnownKey>,
}

/// An outbound channel of ours, as the chain shows it: what [`Ctx::follow`] is handed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    pub tag: Tag,
    /// Lovelace, on chain.
    pub amount: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("config: {0}")]
    Config(#[from] crate::config::Error),
    #[error("commits: {0}")]
    Commits(#[from] crate::commits::Error),
    #[error("channels: {0}")]
    Channels(#[from] channels::Error),
    #[error("channel: {0}")]
    Channel(#[from] channel::Error),
    #[error("peer sent an unverifiable receipt")]
    BadReceipt,
}

impl Ctx {
    /// No channels yet: they come from the chain, through [`Ctx::follow`].
    pub fn init(config: crate::Config) -> Result<Self, Error> {
        config.verify()?;
        let signer = Signer::new(config.signer);
        let commits = Commits::from_config(&config.known_commits)?;
        Ok(Self {
            channels: Channels::new(),
            commits,
            signer,
            known: config.outbound.known_keys,
        })
    }

    pub fn new(channels: Channels, commits: Commits, signer: Signer) -> Self {
        Self {
            channels,
            commits,
            signer,
            known: Vec::new(),
        }
    }

    /// The peers [`Ctx::follow`] adopts channels with.
    pub fn with_known(mut self, known: Vec<channel::KnownKey>) -> Self {
        self.known = known;
        self
    }

    /// Follows the chain. `opened` is, by peer, the opened channel of ours with it that the
    /// caller picked (the richest, say). A channel this rail pays over that is no longer it is
    /// dropped; a new one is adopted: the peer's receipt for it is recovered, or, if it holds
    /// none, the null squash is sent. An adoption that fails is not kept, so the next call
    /// tries again. Peers not known are ignored. Returns each attempted adoption's outcome.
    pub async fn follow(
        &self,
        opened: &BTreeMap<VerifyingKey, Opened>,
    ) -> Vec<(VerifyingKey, Result<(), Error>)> {
        let me = self.signer.verifying_key();
        let mut results = Vec::new();
        for known in &self.known {
            let peer = known.key;
            let want = opened.get(&peer);
            if let Ok(current) = self.channels.get(&peer) {
                if want.is_some_and(|w| &w.tag == current.tag()) {
                    continue;
                }
                self.channels.remove(&peer);
                let keytag = Keytag::from_parts(&me, current.tag());
                tracing::info!(%keytag, %peer, "cln.channel_dropped");
            }
            let Some(want) = want else { continue };
            let keytag = Keytag::from_parts(&me, &want.tag);
            let channel = Channel::new(
                known,
                want.tag.clone(),
                Receipt::new(self.signer.squash(want.tag.clone(), SquashBody::zero())),
                keytag.to_hex(),
            );
            let result = self.adopt(&channel).await;
            if result.is_ok() {
                self.channels.upsert(peer, channel);
                tracing::info!(%keytag, %peer, amount = want.amount, "cln.channel_adopted");
            }
            results.push((peer, result));
        }
        results
    }

    /// Makes `channel` usable: the peer's receipt for it, if it has one, else our null squash.
    async fn adopt(&self, channel: &Channel) -> Result<(), Error> {
        match channel.fetch_receipt().await? {
            Some(wire) => {
                let theirs = Receipt::try_verify(wire, &self.signer.verifying_key(), channel.tag())
                    .map_err(|_| Error::BadReceipt)?;
                channel.apply_sync(theirs)?;
            }
            None => {
                let null = self
                    .signer
                    .squash(channel.tag().clone(), SquashBody::zero());
                channel.squash(null.into_unverified()).await?;
            }
        }
        Ok(())
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        self.signer.verifying_key()
    }

    /// The outbound lookup, for seeding and for admin changes while
    /// running.
    pub fn channels(&self) -> &Channels {
        &self.channels
    }

    /// Look up a payment secret already known to this node, wherever it
    /// came from: our own invoice, a commit we made, or an unlocked cheque
    /// still sitting in an outbound receipt.
    ///
    /// Distinct from the rail's `reveal`, which answers only for locks
    /// this rail committed under and says what it does not know.
    pub fn known_secret(&self, lock: &Lock) -> Option<Secret> {
        match self.commits.get(lock).map(|commit| commit.state) {
            Some(crate::commits::State::Resolved(secret)) => Some(secret),
            _ => None,
        }
        .or_else(|| {
            self.channels
                .all()
                .iter()
                .find_map(|(_, channel)| channel.reveal(lock))
        })
    }

    /// Drops whatever has elapsed. A resolved secret is kept as long as
    /// the commitment it unlocked, and no longer.
    pub fn prune(&self) {
        self.commits.prune(now());
    }

    /// The locks this rail is still waiting on, for the platform's
    /// resolver to poll.
    pub fn in_flight(&self) -> Vec<Lock> {
        self.commits.in_flight()
    }

    // ------------------------------------------------------------------------
    // -- Channel housekeeping
    // ------------------------------------------------------------------------

    /// Fetches whatever receipt the partner has on file for `channel` and
    /// reconciles it into our local state. A `None` (partner has never
    /// seen a squash from us) is a no-op, not an error.
    async fn recover_receipt(&self, channel: &Channel) -> Result<(), Error> {
        let Some(their_wire) = channel.fetch_receipt().await? else {
            return Ok(());
        };
        let their = Receipt::try_verify(their_wire, &self.signer.verifying_key(), channel.tag())
            .map_err(|_| Error::BadReceipt)?;
        channel.apply_sync(their)?;
        Ok(())
    }

    /// Proposes (and locally applies) a new squash from whatever's pending
    /// right now, then pushes it to the partner in the background. Signing
    /// is cheap/local so it happens synchronously; only the network push
    /// is backgrounded.
    fn spawn_dispatch_squash(&self, channel: &Arc<Channel>) {
        // TODO :: review this logic
        let body = match channel.maybe_propose_squash_body() {
            Ok(Some(body)) => body,
            Ok(None) => return,
            Err(err) => {
                tracing::warn!(error = %err, "cln.squash_propose_failed");
                return;
            }
        };
        let squash = self.signer.squash(channel.tag().clone(), body);
        if let Err(err) = channel.apply_squash(squash.clone()) {
            tracing::warn!(error = %err, "cln.squash_apply_failed");
            return;
        }

        let channel = Arc::clone(channel);
        tokio::spawn(async move {
            if let Err(err) = Self::push_squash(&channel, squash).await {
                tracing::warn!(error = %err, "cln.squash_dispatch_failed");
            }
        });
    }

    async fn push_squash(channel: &Channel, squash: Squash<Verified>) -> Result<(), Error> {
        channel.squash(squash.into_unverified()).await?;
        Ok(())
    }

    /// May need to be called more than once to be in sync. Each channel is
    /// synced independently.
    pub async fn sync(&self) -> Vec<(VerifyingKey, Result<(), Error>)> {
        self.prune();
        let mut results = Vec::new();
        for (key, channel) in self.channels.all() {
            let result = self.sync_channel(&channel).await;
            results.push((key, result));
        }
        results
    }

    async fn sync_channel(&self, channel: &Arc<Channel>) -> Result<(), Error> {
        if !channel.has_pending_cheques() {
            return Ok(());
        }
        self.recover_receipt(channel).await?;
        channel.apply_timeout(now().saturating_sub(Duration::from_secs(120)))?;
        if let Some(body) = channel.maybe_propose_squash_body()? {
            let squash = self.signer.squash(channel.tag().clone(), body);
            channel.apply_squash(squash.clone())?;
            Self::push_squash(channel, squash).await?;
        }
        Ok(())
    }
}

/// Konduit supplies the inbound constraints and this rail owns
/// everything after them. One `commit`, no wrapper: the bodies live here
/// because this is where the state is.
impl Rail for Ctx {
    const NAME: &'static str = "cln";
    type QuoteInstruction = QuoteInstruction;
    type CommitInstruction = CommitInstruction;

    /// What the peer charges to carry the instruction. The rail adds
    /// nothing of its own.
    async fn quote(
        &self,
        request: quote::Request<Self::QuoteInstruction>,
    ) -> Result<quote::Response, quote::Error> {
        let channel = self
            .channels
            .get(&request.instruction.payee)
            .map_err(|_| quote::Error::Unroutable(NO_ROUTE.into()))?;
        let quote = channel
            .quote(request.amount)
            .await
            .map_err(|err| quote_failed(&err))?;
        Ok(quote::Response {
            fee: quote.fee,
            timeout: Relative(Duration::from_millis(quote.relative_timeout)),
        })
    }

    /// Commit `instruction.amount`, plus whatever the peer charges to
    /// receive it, outbound to `instruction.key`, within `inbound`.
    ///
    /// There is no error arm: once the outbound cheque is dispatched,
    /// anything short of an answer is `Pending`, because an error read as
    /// a non-payment would chase a payment that may well have been made.
    #[tracing::instrument(
        name = "cln.commit",
        skip_all,
        fields(
            ceiling = request.constraints.amount,
            amount = request.instruction.amount,
            timeout = %request.constraints.timeout,
            lock = %request.constraints.lock,
        )
    )]
    async fn commit(
        &self,
        request: commit::Request<Self::CommitInstruction>,
    ) -> Result<commit::Response, commit::Error> {
        let inbound = request.constraints;
        let instruction = request.instruction;
        // Constraints first, since refusing them costs nothing and
        // touches no network.
        if instruction.amount > inbound.amount {
            return Err(commit::BeforeError::InsufficientMargin(format!(
                "instructed to pay {} with {} claimable net of fee",
                instruction.amount, inbound.amount
            ))
            .into());
        }
        if inbound.timeout.is_zero() {
            return Err(commit::BeforeError::InsufficientMargin(
                "no time left to make an outbound commitment".to_string(),
            )
            .into());
        }
        let channel = match self.channels.get(&instruction.payee) {
            Ok(channel) => channel,
            Err(_) => {
                return Err(
                    commit::BeforeError::Quote(quote::Error::Unroutable(NO_ROUTE.into())).into(),
                );
            }
        };

        // The peer is a konduit, so being paid costs its own fee: the
        // outbound cheque carries the payee's amount plus that. What it
        // comes to is the peer's own quote, the same one this rail's
        // `quote` passed upstream, so the inbound cheque is already sized
        // for it.
        let peer = match channel.quote(instruction.amount).await {
            Ok(quote) => quote,
            Err(err) => return Err(commit::BeforeError::Quote(quote_failed(&err)).into()),
        };
        let outbound = instruction.amount.saturating_add(peer.fee);
        if outbound > inbound.amount {
            return Err(commit::BeforeError::InsufficientMargin(format!(
                "paying {} costs {outbound} with the peer's fee, with {} claimable net of ours",
                instruction.amount, inbound.amount
            ))
            .into());
        }

        // Our receipt tracking is in-memory only, so it can lag behind
        // whatever the partner already has on file (e.g. after a
        // restart). Recover it before proposing an index, so we don't
        // propose one that collides with state the partner has seen.
        if let Err(err) = self.recover_receipt(&channel).await {
            return Err(
                commit::BeforeError::Quote(quote::Error::RailUnavailable(err.to_string())).into(),
            );
        }

        let timeout = inbound.timeout.absolute(now());
        let index = channel.propose_index();
        match self
            .commits
            .claim(inbound.lock, Commit::new(index, outbound, timeout))
        {
            // The lock is the idempotency key: this is what the commit
            // already made under it came to, not a second payment.
            Claim::Existing(outcome) => return outcome,
            Claim::Fresh => {}
        }

        let body = ChequeBody::new(index, outbound, timeout, inbound.lock);
        let locked = self.signer.locked(channel.tag().clone(), body);
        if let Err(err) = channel.apply_locked(locked.clone()) {
            // Nothing is sent, so the claim is given up and a retry
            // under this lock is free to proceed.
            self.commits.release(&inbound.lock);
            return Err(
                commit::BeforeError::Quote(quote::Error::RailUnavailable(format!(
                    "outbound channel: {err}"
                )))
                .into(),
            );
        }

        // The peer is the payee — a lookup keyed by payee is a peer
        // table, not a route table — so this is its terminal pay.
        let outcome = match channel.pay(locked.into_unverified()).await {
            Ok(outcome) => outcome,
            Err(err) => {
                // Dispatched. Whether it paid is not ours to say.
                tracing::warn!(error = %err, "cln.commit_unanswered");
                return Ok(commit::Response::Pending);
            }
        };
        let PayOutcome::Success(secret) = outcome else {
            return Ok(commit::Response::Pending);
        };

        // Cache the secret before anything can squash the unlocked
        // cheque that carries it out of the receipt.
        if let Err(err) = self.commits.resolve(&inbound.lock, secret) {
            tracing::error!(error = %err, "cln.secret_record_failed");
        }
        if let Err(err) = channel.apply_secret(secret) {
            tracing::warn!(error = %err, "cln.secret_apply_failed");
        }
        // Get the resulting squash to the partner as soon as possible,
        // but in the background: the caller is waiting on this answer and
        // doesn't need to wait on that round-trip too.
        self.spawn_dispatch_squash(&channel);
        Ok(commit::Response::Success(secret))
    }

    /// Delayed resolution for a lock this rail committed under.
    async fn reveal(&self, lock: &Lock) -> commit::Resolution {
        if let Some(commit) = self.commits.get(lock) {
            return commit.resolution(now());
        }
        // Not ours, or pruned — though an outbound receipt may still
        // carry the unlocked cheque.
        match self
            .channels
            .all()
            .iter()
            .find_map(|(_, channel)| channel.reveal(lock))
        {
            Some(secret) => commit::Resolution::Success(secret),
            None => commit::Resolution::Unknown,
        }
    }
}

/// What a quote that found no channel, or whose peer said no, tells upstream.
const NO_ROUTE: &str = "no route found";

/// The peer's quote failure, as it goes upstream: short. The peer's own answer is logged here,
/// not relayed.
fn quote_failed(err: &channel::Error) -> quote::Error {
    tracing::warn!(error = %err, "cln.quote_failed");
    match err {
        channel::Error::Transport(_) => quote::Error::RailUnavailable(String::new()),
        _ => quote::Error::Unroutable(NO_ROUTE.into()),
    }
}

#[cfg(test)]
mod quote_failed_tests {
    use super::*;

    #[test]
    fn a_peer_that_said_no_is_no_route_and_one_not_reached_is_unavailable() {
        let said_no = channel::Error::Peer {
            status: "400 Bad Request".into(),
            body: "data: channel : no backing: channel not funded on-chain".into(),
        };
        let e = quote_failed(&said_no);
        assert_eq!(
            (e.slug(), e.detail()),
            ("unroutable", "no route found".into())
        );
        let not_reached = channel::Error::Transport("connection refused".into());
        let e = quote_failed(&not_reached);
        assert_eq!(
            (e.slug(), e.detail()),
            ("rail-unavailable", "rail unavailable".into())
        );
    }
}
