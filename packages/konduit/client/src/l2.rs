use crate::{
    Adaptor,
    core::{ChequeBody, Duration, Lock, Locked, SigningKey, Squash, SquashBody},
};
use anyhow::anyhow;
use http_client::Transport;
use konduit_l2_dto::{commit, info, quote, receipt, squash};
use konduit_tx::{to_signing_key, to_verifying_key};
use web_time::{SystemTime, UNIX_EPOCH};

/// How much longer than the quoted minimum a cheque is written for, to
/// cover the time it spends in flight — across every hop, since each one
/// quoted its own margin on the assumption the cheque would still be
/// good on arrival.
const TRANSIT_ALLOWANCE_MS: u64 = 30_000;

pub struct Client<'a, T: Transport> {
    adaptor: &'a Adaptor<T>,
    signing_key: &'a SigningKey,
}

impl<'a, T> Client<'a, T>
where
    T: Transport,
    T::Error: Into<anyhow::Error>,
{
    pub fn new(adaptor: &'a Adaptor<T>, signing_key: &'a SigningKey) -> Self {
        Self {
            adaptor,
            signing_key,
        }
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
    ) -> anyhow::Result<quote::Response> {
        self.adaptor.quote(rail, amount, instruction).await
    }

    pub async fn squash_status(&self) -> anyhow::Result<squash::Response> {
        self.adaptor.squash_status().await
    }

    pub async fn receipt(&self) -> anyhow::Result<receipt::Response> {
        self.adaptor.receipt().await
    }

    /// Commits the quoted payment: hands over a cheque with the same `rail`
    /// and `instruction` that quote was taken against. The pay flow resolves
    /// the resulting inbound leg separately through [`Self::squash`]. The
    /// `anyhow::Result` also carries client/transport failures such as an
    /// unreachable adaptor; those are distinct from the rail's handled error.
    pub async fn commit(
        &self,
        rail: &str,
        lock: Lock,
        quote: &quote::Response,
        instruction: Vec<u8>,
    ) -> anyhow::Result<commit::Response> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("failed calculate duration since UNIX epoch ?!")
            .as_millis() as u64;

        // The quoted timeout is a minimum the cheque must still satisfy
        // when it arrives, not when it is signed, so the payer adds its
        // own allowance for the trip. Without one the window is exactly
        // consumed by the first konduit's margin and nothing is left for
        // the hop after it.
        let timeout = Duration::from_millis(now + quote.relative_timeout + TRANSIT_ALLOWANCE_MS);

        let body = ChequeBody::new(quote.index, quote.amount, timeout, lock);

        let tag = self.adaptor.tag().ok_or(anyhow!("no tag set on adaptor"))?;

        let locked = Locked::make(&to_signing_key(self.signing_key.clone()), tag, body);

        self.adaptor
            .commit(rail, locked.into_unverified(), instruction)
            .await
    }

    pub async fn squash(&self, squash_body: SquashBody) -> anyhow::Result<squash::Response> {
        let tag = self.adaptor.tag().ok_or(anyhow!("no tag set on adaptor"))?;
        let squash = Squash::make(&to_signing_key(self.signing_key.clone()), tag, squash_body);
        self.adaptor.squash(squash.into_unverified()).await
    }

    /// Synchronize with an adaptor. 'expected_unlockeds' can be used by the client to ensure
    /// that the adaptor isn't trying to squash a very old cheque that should be considered
    /// expired.
    ///
    /// Returns unlocked cheques that have been squashed, if any.
    ///
    /// FIXME :: this function needs review!! Server now defaults to saying incomplete regardless.
    /// Clients job to decide whether its incomplete.
    pub async fn sync(
        &self,
        squash: squash::Response,
        and_confirm: bool,
        known_lock: impl Fn(Lock) -> bool,
    ) -> anyhow::Result<Vec<Lock>> {
        let tag = self.adaptor.tag().ok_or(anyhow!("no tag set on adaptor"))?;
        match squash {
            squash::Response::Complete => {
                log::info!("nothing to squash");
                Ok(vec![])
            }
            squash::Response::Incomplete(st) if and_confirm => {
                if *st.current.body() == st.proposal {
                    log::info!("ACTUALLY COMPLETE");
                    return Ok(vec![]);
                }
                log::info!("squash incomplete; verifying...");

                let verifying_key = to_verifying_key(self.signing_key.to_verification_key());

                // 1. Verify the current squash
                let Ok(current) = st.current.try_verify(&verifying_key, tag) else {
                    return Err(anyhow!("current squash does not verify"));
                };
                log::info!("currently squashed = {}", current.amount());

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
                // FIXME :: This is just wrong but WILL NOT be fixed on this branch. see konduit-wire.
                let mut squashed_unlockeds = vec![];
                let unlocked_value = st.unlockeds.into_iter().try_fold(0, |value, unlocked| {
                    if unlocked.index() <= current_squash_index {
                        log::warn!(
                            "adaptor trying to replay an old squash with index={}, but current squash is at index={}",
                            unlocked.index(),
                            current_squash_index,
                        );
                        Ok::<u64, anyhow::Error>(value)

                    } else if known_lock(unlocked.lock()) {
                        // NOTE: No error raised here, because it'll be raised below as the squash
                        // amount wouldn't match.
                        log::warn!(
                            "adaptor reported an unexpected, likely expired, unlocked: {unlocked:?}"
                        );
                        Ok(value)
                    } else {
                        squashed_unlockeds.push(unlocked.lock());
                        Ok(value + unlocked.amount())
                    }
                })?;

                log::info!("total unlocked = {}", unlocked_value);

                if st.proposal.amount() > current.amount() + unlocked_value {
                    return Err(anyhow!(
                        "adaptor requesting to squash more than provably owed : {} vs {}",
                        st.proposal.amount(),
                        current.amount() + unlocked_value,
                    ));
                }

                log::info!("proposal = {:?}", st.proposal);

                let res = self.squash(st.proposal).await?;

                // Synchronize again with the adaptor, in case there are now  more squashes to do.
                // In most cases, this should simply hit the Complete case.
                let extra_squashes = Box::pin(self.sync(res, and_confirm, known_lock)).await?;

                Ok(squashed_unlockeds
                    .into_iter()
                    .chain(extra_squashes)
                    .collect())
            }
            squash::Response::Stale(_) | squash::Response::Incomplete(_) => {
                log::info!("squash stale or incomplete");
                Ok(vec![])
            }
        }
    }
}
