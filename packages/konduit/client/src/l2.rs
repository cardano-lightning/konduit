use crate::{
    Adaptor, adaptor,
    core::{ChequeBody, Duration, Keytag, Lock, Locked, Squash, SquashBody},
    signer::Signer,
    stubs::{self, Stub, StubChange, Stubs},
};
use http_client::Transport;
use konduit_l2_dto::{commit, info, quote, receipt, squash};
use web_time::{SystemTime, UNIX_EPOCH};

/// How much longer than the quoted minimum a cheque is written for, to
/// cover the time it spends in flight — across every hop, since each one
/// quoted its own margin on the assumption the cheque would still be
/// good on arrival.
const TRANSIT_ALLOWANCE_MS: u64 = 30_000;

/// Why an exchange with an adaptor failed. Which adaptor, the caller knows: [`crate::Error`] says.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error(transparent)]
    Adaptor(#[from] adaptor::Error),
    /// The [`Adaptor`] speaks for no channel: give it a keytag.
    #[error("no channel set on the adaptor client")]
    NoTag,
    #[error("signing failed: {0}")]
    Sign(String),
    #[error(transparent)]
    Stubs(#[from] stubs::Error),
    /// The adaptor sent, as the squash it holds from us, one we didn't sign.
    #[error("the squash the adaptor holds does not verify")]
    Unverified,
    /// The adaptor asks us to squash more than the cheques it shows unlocked add up to.
    #[error("adaptor asks to squash {asked}, more than provably owed ({owed})")]
    Overclaim { asked: u64, owed: u64 },
}

pub struct Client<'a, T: Transport, S: Signer> {
    adaptor: &'a Adaptor<T>,
    signer: &'a S,
}

impl<'a, T, S> Client<'a, T, S>
where
    T: Transport,
    S: Signer,
{
    pub fn new(adaptor: &'a Adaptor<T>, signer: &'a S) -> Self {
        Self { adaptor, signer }
    }

    pub fn info(&self) -> &info::Response<info::TxHelp> {
        self.adaptor.info()
    }

    /// Quotes carrying `instruction` onward over `rail`.
    ///
    /// This knows no rail: the name goes in the path and the instruction
    /// travels as bytes, both of them the caller's to choose. Paying the
    /// adaptor itself is not a special case — it is konduit's own
    /// reserved name with an empty instruction, picked like any other.
    pub async fn quote(
        &self,
        rail: &str,
        amount: u64,
        instruction: Vec<u8>,
    ) -> Result<quote::Response, Error> {
        Ok(self.adaptor.quote(rail, amount, instruction).await?)
    }

    pub async fn squash_status(&self) -> Result<squash::Response, Error> {
        Ok(self.adaptor.squash_status().await?)
    }

    pub async fn receipt(&self) -> Result<receipt::Response, Error> {
        Ok(self.adaptor.receipt().await?)
    }

    /// Hands over a cheque for `quote`, with the same `rail` and
    /// `instruction` that quote was taken against.
    ///
    /// `stubs` are consulted first, and the new stub is handed to `save` before anything is
    /// sent: a lock already committed elsewhere (another channel, or another index) is
    /// refused. Only the very same cheque may be signed again.
    ///
    /// Callers that keep their own state use [`Self::prepare`] and
    /// [`Self::send`] directly, saving in between.
    pub async fn commit(
        &self,
        stubs: &mut Stubs,
        save: &mut impl FnMut(&StubChange) -> Result<(), std::io::Error>,
        rail: &str,
        lock: Lock,
        quote: &quote::Response,
        instruction: Vec<u8>,
    ) -> Result<commit::Response, Error> {
        let now = now();
        stubs.commit(StubChange::Gc { now }, save)?;
        let (locked, stub) = self.prepare(stubs, lock, quote, now).await?;
        stubs.commit(StubChange::Issue { lock, stub }, save)?;
        self.send(rail, locked, instruction).await
    }

    /// Checks `stubs` allow it, then signs the cheque for `quote`. Nothing is
    /// recorded and nothing is sent: record the returned stub *before*
    /// [`Self::send`], or a crash can lose a payment that went out.
    pub async fn prepare(
        &self,
        stubs: &Stubs,
        lock: Lock,
        quote: &quote::Response,
        now: Duration,
    ) -> Result<(Locked, Stub), Error> {
        // The quoted timeout is a minimum the cheque must still satisfy
        // when it arrives, not when it is signed, so the payer adds its
        // own allowance for the trip. Without one the window is exactly
        // consumed by the first konduit's margin and nothing is left for
        // the hop after it.
        let timeout =
            Duration::from_millis(u64::from(now) + quote.relative_timeout + TRANSIT_ALLOWANCE_MS);

        let body = ChequeBody::new(quote.index, quote.amount, timeout, lock);

        let tag = self.adaptor.tag().ok_or(Error::NoTag)?;
        let keytag = Keytag::new(&self.signer.verifying_key(), tag);

        stubs.admit(&lock, &keytag, quote.index, now)?;

        let signature = self
            .signer
            .sign(&tag.data(&body))
            .await
            .map_err(|e| Error::Sign(e.to_string()))?;
        let stub = Stub {
            keytag,
            index: quote.index,
            timeout,
        };
        Ok((Locked::new(body, signature), stub))
    }

    /// Hands a prepared cheque to the adaptor.
    pub async fn send(
        &self,
        rail: &str,
        locked: Locked,
        instruction: Vec<u8>,
    ) -> Result<commit::Response, Error> {
        Ok(self.adaptor.commit(rail, locked, instruction).await?)
    }

    pub async fn squash(&self, squash_body: SquashBody) -> Result<squash::Response, Error> {
        let tag = self.adaptor.tag().ok_or(Error::NoTag)?;
        let signature = self
            .signer
            .sign(&tag.data(&squash_body))
            .await
            .map_err(|e| Error::Sign(e.to_string()))?;
        Ok(self
            .adaptor
            .squash(Squash::new(squash_body, signature))
            .await?)
    }

    /// Synchronize with an adaptor. Only unlocked cheques `stubs` show we signed, on this
    /// channel at that index and not yet expired, are squashed; anything else the adaptor
    /// offers is left out, and the amount check below then rejects the proposal.
    ///
    /// Returns unlocked cheques that have been squashed, if any.
    ///
    /// Whether there is anything to squash is the client's call ([`needs_squash`]), not the
    /// server's: the server says `Incomplete` whenever it has a proposal.
    pub async fn sync(
        &self,
        squash: squash::Response,
        and_confirm: bool,
        stubs: &Stubs,
    ) -> Result<Vec<Lock>, Error> {
        Ok(self
            .sync_tracked(squash, and_confirm, stubs)
            .await?
            .squashed)
    }

    /// [`Self::sync`], also saying where the channel stands after it, as far as the
    /// exchange showed.
    pub async fn sync_tracked(
        &self,
        squash: squash::Response,
        and_confirm: bool,
        stubs: &Stubs,
    ) -> Result<Synced, Error> {
        let tag = self.adaptor.tag().ok_or(Error::NoTag)?;
        match squash {
            squash::Response::Complete => {
                tracing::debug!("l2.squash_none");
                Ok(Synced::default())
            }
            squash::Response::Incomplete(ref st) if !needs_squash(&squash) => {
                tracing::debug!("l2.squash_none");
                Ok(Synced {
                    squashed: vec![],
                    signed: false,
                    standing: Some(Standing::of(st.current.body(), st)),
                })
            }
            squash::Response::Incomplete(st) if and_confirm => {
                tracing::debug!("l2.squash_verifying");

                let verifying_key = self.signer.verifying_key();
                let keytag = Keytag::new(&verifying_key, tag);
                let now = now();

                // Where we stand once the proposal is signed, unless a further round says more.
                let standing = Standing::of(&st.proposal, &st);

                // 1. Verify the current squash
                let Ok(current) = st.current.try_verify(&verifying_key, tag) else {
                    return Err(Error::Unverified);
                };
                tracing::debug!(
                    amount = current.amount(),
                    index = current.index(),
                    "l2.squash_current"
                );

                let current_squash_index = current.index();

                // 2. Sum-verify all the unlockeds
                //
                // NOTE: Handling timeouts when verifying unlocked
                //
                // There's an ambiguity when payments aren't resolved immediately. From a consumer
                // standpoint, their 'authorisation' is out there in the wild and the payment
                // may be valid up until its timeout.
                //
                // However, consumers may not be online at the moment adaptors get to know the
                // secret, and thus may be unable to squash. This is a scenario where an adaptor
                // may need to sub directly from the L1, without which it has no guarantee to get
                // its due back.
                //
                // Yet, the adaptor may still attempt to squash the unlocked cheque since there's
                // only a limited number of cheques that can be subbed but not squashed on-chain
                // (limitation imposed by the smart contract layer).
                //
                // When a client comes back online, an Adaptor may thus attempt to squash cheques
                // that are technically expired. In principle, this is not an issue because:
                //
                // - the adaptor is capable of providing the secret, which means that
                // we can reasonably assume that the other end of the payment got its due
                // and released it.
                //
                // - the locked cheque was still emitted (signed) by the consumer, so they
                // definitely intented to make that payment.
                //
                // So, it is only truly an issue for the consumer when it comes to determining its
                // currently available balance: a consumer needs to be able to rely on the cheque
                // to timeout eventually so that it can update its own reported state.
                //
                // FIXME :: expired-but-secret-known unlockeds are refused here (`stubs.expects`), so
                // the consumer's reported balance can disagree with what the adaptor squashes. Not
                // fixed on this branch: it waits on the wire change in docs/adrs/xx-wire.md, which
                // is still a stub with no decision.
                let mut squashed_unlockeds = vec![];
                let unlocked_value = st.unlockeds.into_iter().fold(0, |value, unlocked| {
                    if unlocked.index() <= current_squash_index {
                        tracing::warn!(
                            index = unlocked.index(),
                            squash_index = current_squash_index,
                            "l2.unlocked_replayed"
                        );
                        value
                    } else if !stubs.expects(&unlocked.lock(), &keytag, unlocked.index(), now) {
                        // NOTE: No error raised here, because it'll be raised below as the squash
                        // amount wouldn't match.
                        tracing::warn!(
                            lock = %unlocked.lock(),
                            index = unlocked.index(),
                            amount = unlocked.amount(),
                            "l2.unlocked_unexpected"
                        );
                        value
                    } else {
                        squashed_unlockeds.push(unlocked.lock());
                        value + unlocked.amount()
                    }
                });

                tracing::debug!(amount = unlocked_value, "l2.unlocked_total");

                if st.proposal.amount() > current.amount() + unlocked_value {
                    return Err(Error::Overclaim {
                        asked: st.proposal.amount(),
                        owed: current.amount() + unlocked_value,
                    });
                }

                tracing::debug!(
                    amount = st.proposal.amount(),
                    index = st.proposal.index(),
                    "l2.squash_proposed"
                );

                let res = self.squash(st.proposal).await?;

                // Synchronize again with the adaptor, in case there are now  more squashes to do.
                // In most cases, this should simply hit the Complete case.
                let extra = Box::pin(self.sync_tracked(res, and_confirm, stubs)).await?;

                Ok(Synced {
                    squashed: squashed_unlockeds
                        .into_iter()
                        .chain(extra.squashed)
                        .collect(),
                    signed: true,
                    standing: extra.standing.or(Some(standing)),
                })
            }
            squash::Response::Stale(st) | squash::Response::Incomplete(st) => {
                tracing::debug!("l2.squash_stale");
                Ok(Synced {
                    squashed: vec![],
                    signed: false,
                    standing: Some(Standing::of(st.current.body(), &st)),
                })
            }
        }
    }
}

/// What [`Client::sync_tracked`] did, and where it left the channel.
#[derive(Debug, Clone, Default)]
pub struct Synced {
    /// The unlocked cheques squashed.
    pub squashed: Vec<Lock>,
    /// Whether we signed a squash.
    pub signed: bool,
    /// Where the channel stands, if the exchange showed it (a bare `Complete` doesn't).
    pub standing: Option<Standing>,
}

/// Where a channel stands on L2, as an adaptor's squash status shows it. Not checked: a view
/// to show, not a basis for deciding anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Standing {
    /// The latest squash: the one we hold, or the one we just signed.
    pub squash: SquashBody,
    /// What the adaptor holds beyond it: locked cheques, and unlocked ones the squash
    /// doesn't cover.
    pub held: u64,
}

impl Standing {
    /// Where an adaptor's squash status shows the channel standing, unchecked: the squash we
    /// hold, and what the adaptor holds beyond it. A bare `Complete` shows nothing.
    pub fn from_status(status: &squash::Response) -> Option<Self> {
        match status {
            squash::Response::Complete => None,
            squash::Response::Incomplete(st) | squash::Response::Stale(st) => {
                Some(Self::of(st.current.body(), st))
            }
        }
    }

    fn of(squash: &SquashBody, status: &squash::Proposal) -> Self {
        let locked: u64 = status.lockeds.iter().map(|l| l.body().amount()).sum();
        let unlocked: u64 = status
            .unlockeds
            .iter()
            .filter(|u| !squash.is_index_squashed(u.index()))
            .map(|u| u.amount())
            .sum();
        Self {
            squash: squash.clone(),
            held: locked + unlocked,
        }
    }
}

/// Is there anything to squash? The server defaults to `Incomplete` whenever it holds a proposal,
/// so completeness is decided here: a proposal equal to the squash we already hold changes
/// nothing. `Stale` is the server saying there is nothing to squash, and is left alone.
pub fn needs_squash(status: &squash::Response) -> bool {
    match status {
        squash::Response::Incomplete(st) => *st.current.body() != st.proposal,
        squash::Response::Complete | squash::Response::Stale(_) => false,
    }
}

/// Does the adaptor's answer show the null squash as the latest squash it holds from us? After
/// we send one, that means it took it (or had it already). A bare `Complete` shows nothing.
pub fn holds_null_squash(status: &squash::Response) -> bool {
    match status {
        squash::Response::Incomplete(st) | squash::Response::Stale(st) => {
            *st.current.body() == SquashBody::default()
        }
        squash::Response::Complete => false,
    }
}

/// What a squash exchange did. The null squash is a squash like any other: accepted, it is
/// `Squashed` at index 0, amount 0, no locks.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "kind", rename_all = "snake_case"))]
pub enum SquashOutcome {
    /// Nothing was signed.
    Unchanged,
    /// We signed a squash: where it stands now, and the unlocked cheques it took in.
    Squashed {
        index: u64,
        amount: u64,
        locks: Vec<Lock>,
    },
}

/// Now, as the duration since the unix epoch.
pub(crate) fn now() -> Duration {
    Duration::from_millis(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the clock is past the unix epoch")
            .as_millis() as u64,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exchange_failures_say_what_failed() {
        assert_eq!(
            Error::Overclaim { asked: 9, owed: 5 }.to_string(),
            "adaptor asks to squash 9, more than provably owed (5)"
        );
        assert_eq!(
            Error::NoTag.to_string(),
            "no channel set on the adaptor client"
        );
    }
    use konduit_core::{Indexes, Signature, Squash, SquashBody, SquashProposal};

    fn proposal(current: SquashBody, proposal: SquashBody) -> SquashProposal {
        SquashProposal {
            proposal,
            current: Squash::new(current, Signature::from([0u8; 64])),
            unlockeds: vec![],
            lockeds: vec![],
        }
    }

    fn body(amount: u64, index: u64) -> SquashBody {
        SquashBody::new(amount, index, Indexes::default()).expect("a valid body")
    }

    #[test]
    fn complete_needs_nothing() {
        assert!(!needs_squash(&squash::Response::Complete));
    }

    #[test]
    fn incomplete_with_an_unchanged_proposal_needs_nothing() {
        let p = proposal(body(5, 2), body(5, 2));
        assert!(!needs_squash(&squash::Response::Incomplete(p)));
    }

    #[test]
    fn incomplete_with_a_new_proposal_needs_a_squash() {
        let p = proposal(body(5, 2), body(9, 3));
        assert!(needs_squash(&squash::Response::Incomplete(p)));
    }

    #[test]
    fn a_null_current_squash_is_held() {
        let p = proposal(SquashBody::default(), SquashBody::default());
        assert!(holds_null_squash(&squash::Response::Incomplete(p)));
        let p = proposal(body(5, 2), body(5, 2));
        assert!(!holds_null_squash(&squash::Response::Incomplete(p)));
        assert!(!holds_null_squash(&squash::Response::Complete));
    }

    #[test]
    fn stale_is_left_alone() {
        let p = proposal(body(5, 2), body(9, 3));
        assert!(!needs_squash(&squash::Response::Stale(p)));
    }
}
