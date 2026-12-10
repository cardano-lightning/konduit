//! The stubs: the counterfoil of every locked cheque this consumer has signed.
//!
//! A lock identifies a payment. A consumer must never end up paying one lock
//! twice, whether over the same channel (another index), or over another
//! channel entirely (another adaptor). The client is stateless, so the stubs are
//! handed in: the caller decides where they live, the client decides what they
//! mean.
//!
//! The one thing allowed to share a lock is a *replacement*: the same channel
//! and the same index, i.e. the same cheque, re-signed (a retry, say).
//!
//! [`Stubs`] never reads a clock: every time-dependent method is handed `now`,
//! so callers (and tests) own time, and wasm and native agree on it.
//!
//! [`Stubs`] is plain data (minicbor, and serde with the `serde` feature), so
//! encode it however suits: `minicbor::to_vec(&stubs)`, `minicbor::decode(&bytes)`.
//! A change that guards a cheque goes through [`Stubs::commit`], which hands it to the
//! caller's `save` *before* applying it, so a crash can't lose a payment that went out.

use crate::core::{Duration, Keytag, Lock};
use std::collections::BTreeMap;
use std::io;

/// How long past a cheque's own timeout its stub is kept by default. Absorbs clock skew between
/// consumer and adaptor, and an adaptor holding on to a cheque a little longer than strictly
/// needed.
/// Why a change to the stubs didn't go ahead.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The lock is on a live cheque on another channel, or at another index.
    #[error(
        "lock {lock} is already committed on channel {} at index {}; refusing it on channel {keytag} at index {index}",
        prior.keytag,
        prior.index
    )]
    Committed {
        lock: Lock,
        prior: Stub,
        keytag: Keytag,
        index: u64,
    },
    /// The caller's `save` failed: nothing changed.
    #[error("saving stubs: {0}")]
    Save(io::Error),
}

pub fn default_grace() -> Duration {
    Duration::from_secs(60)
}

/// The stub of a signed cheque: where, and until when, its lock was signed.
#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Stub {
    /// The channel: consumer key and tag.
    #[n(0)]
    pub keytag: Keytag,
    #[n(1)]
    pub index: u64,
    /// The cheque's own timeout. The stub is kept a grace period past it.
    #[n(2)]
    pub timeout: Duration,
}

/// The stubs of every lock signed and still on record, and how long past its timeout each is
/// kept. No I/O, no clock.
#[derive(Debug, Clone, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Stubs {
    #[n(0)]
    grace: Duration,
    #[n(1)]
    stubs: BTreeMap<Lock, Stub>,
}

impl Default for Stubs {
    fn default() -> Self {
        Self::new(default_grace())
    }
}

impl Stubs {
    pub fn new(grace: Duration) -> Self {
        Self {
            grace,
            stubs: BTreeMap::new(),
        }
    }

    pub fn grace(&self) -> Duration {
        self.grace
    }

    fn live(&self, stub: &Stub, now: Duration) -> bool {
        stub.timeout.saturating_add(self.grace) > now
    }

    pub fn len(&self) -> usize {
        self.stubs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.stubs.is_empty()
    }

    pub fn get(&self, lock: &Lock) -> Option<Stub> {
        self.stubs.get(lock).cloned()
    }

    /// May `lock` be signed for `(keytag, index)`? Only if it is new, or the
    /// very same cheque again.
    pub fn admit(
        &self,
        lock: &Lock,
        keytag: &Keytag,
        index: u64,
        now: Duration,
    ) -> Result<(), Error> {
        match self.get(lock).filter(|prior| self.live(prior, now)) {
            Some(prior) if prior.keytag != *keytag || prior.index != index => {
                Err(Error::Committed {
                    lock: *lock,
                    prior,
                    keytag: keytag.clone(),
                    index,
                })
            }
            _ => Ok(()),
        }
    }

    /// The stub `lock` was signed on, if it's still live (as [`Self::admit`] counts it).
    pub fn live_stub(&self, lock: &Lock, now: Duration) -> Option<Stub> {
        self.get(lock).filter(|stub| self.live(stub, now))
    }

    /// Is `lock` expected to turn up unlocked on `(keytag, index)`?
    pub fn expects(&self, lock: &Lock, keytag: &Keytag, index: u64, now: Duration) -> bool {
        self.get(lock)
            .is_some_and(|s| s.keytag == *keytag && s.index == index && self.live(&s, now))
    }

    /// Records a signed lock. A replacement can only extend how long we remember.
    pub fn record(&mut self, lock: Lock, stub: Stub) {
        let timeout = self
            .stubs
            .get(&lock)
            .map_or(stub.timeout, |p| p.timeout.max(stub.timeout));
        self.stubs.insert(lock, Stub { timeout, ..stub });
    }

    /// Is there any stub [`Self::gc`] would drop?
    pub fn has_expired(&self, now: Duration) -> bool {
        self.stubs.values().any(|s| !self.live(s, now))
    }

    /// Drops every stub past its timeout and grace; returns how many went.
    pub fn gc(&mut self, now: Duration) -> usize {
        let before = self.stubs.len();
        let grace = self.grace;
        self.stubs
            .retain(|_, s| s.timeout.saturating_add(grace) > now);
        before - self.stubs.len()
    }

    /// Pure and deterministic: the stubs are the fold of their changes.
    pub fn apply(&mut self, change: &StubChange) {
        match change {
            StubChange::Issue { lock, stub } => self.record(*lock, stub.clone()),
            StubChange::Gc { now } => {
                self.gc(*now);
            }
        }
    }

    /// Hands `change` to `save`, then applies it. `save` appends it somewhere durable (now and
    /// then, save a snapshot and start the log afresh). If `save` fails nothing changes, and
    /// the caller must not send the cheque. A gc with nothing to drop is no change: nothing is
    /// saved.
    pub fn commit(
        &mut self,
        change: StubChange,
        save: &mut impl FnMut(&StubChange) -> Result<(), io::Error>,
    ) -> Result<(), Error> {
        if let StubChange::Gc { now } = change
            && !self.has_expired(now)
        {
            return Ok(());
        }
        save(&change).map_err(Error::Save)?;
        self.apply(&change);
        Ok(())
    }
}

/// Where a caller keeps [`Stubs`] saved: each change goes to it before it is applied.
pub type Save = Box<dyn FnMut(&StubChange) -> Result<(), io::Error>>;

/// One step of [`Stubs`]. Small, so saving it is an append, not a rewrite.
#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
pub enum StubChange {
    /// A cheque for `lock` was signed.
    #[n(0)]
    Issue {
        #[n(0)]
        lock: Lock,
        #[n(1)]
        stub: Stub,
    },
    /// Stubs past their timeout and grace, as of `now`, were dropped.
    #[n(1)]
    Gc {
        #[n(0)]
        now: Duration,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keytag(n: u8) -> Keytag {
        Keytag::try_from([vec![1u8; 32], vec![n]].concat()).unwrap()
    }
    fn issued(n: u8, index: u64, timeout_ms: u64) -> Stub {
        Stub {
            keytag: keytag(n),
            index,
            timeout: Duration::from_millis(timeout_ms),
        }
    }

    #[test]
    fn replacement_ok_double_payment_refused() {
        let lock = Lock([7; 32]);
        let now = Duration::from_millis(0);
        let mut stubs = Stubs::new(Duration::from_millis(0));
        assert!(stubs.admit(&lock, &keytag(1), 3, now).is_ok());
        stubs.record(lock, issued(1, 3, 1000));

        assert!(
            stubs.admit(&lock, &keytag(1), 3, now).is_ok(),
            "same cheque"
        );
        let e = stubs.admit(&lock, &keytag(1), 4, now).unwrap_err();
        assert!(
            e.to_string()
                .starts_with(&format!("lock {lock} is already committed on channel ")),
            "{e}"
        );
        assert!(
            stubs.admit(&lock, &keytag(2), 3, now).is_err(),
            "other channel"
        );
    }

    #[test]
    fn a_stub_is_live_until_its_timeout_and_grace() {
        let lock = Lock([7; 32]);
        let mut stubs = Stubs::new(Duration::from_millis(10));
        assert_eq!(stubs.live_stub(&lock, Duration::from_millis(0)), None);
        stubs.record(lock, issued(1, 3, 1000));
        assert_eq!(
            stubs.live_stub(&lock, Duration::from_millis(1009)),
            Some(issued(1, 3, 1000))
        );
        assert_eq!(stubs.live_stub(&lock, Duration::from_millis(1010)), None);
    }

    #[test]
    fn forgotten_after_gc() {
        let lock = Lock([7; 32]);
        let mut stubs = Stubs::new(Duration::from_millis(0));
        stubs.record(lock, issued(1, 3, 1000));
        let later = Duration::from_millis(1000);
        assert!(stubs.admit(&lock, &keytag(2), 9, later).is_ok());
        assert!(!stubs.expects(&lock, &keytag(1), 3, later));
        assert_eq!(stubs.gc(later), 1);
        assert!(stubs.get(&lock).is_none());
    }

    #[test]
    fn cbor_round_trip() {
        let mut stubs = Stubs::new(Duration::from_millis(0));
        stubs.record(Lock([1; 32]), issued(1, 3, 1000));
        stubs.record(Lock([2; 32]), issued(2, 5, 2000));
        let bytes = minicbor::to_vec(&stubs).unwrap();
        let back: Stubs = minicbor::decode(&bytes).unwrap();
        assert_eq!(back.get(&Lock([2; 32])), stubs.get(&Lock([2; 32])));
        assert_eq!(minicbor::to_vec(&back).unwrap(), bytes);
        assert!(minicbor::decode::<Stubs>(&[0x80]).is_err());
    }

    #[test]
    fn commit_saves_each_change_and_replay_rebuilds_the_stubs() {
        let mut saved = Vec::<StubChange>::new();
        let mut save = |change: &StubChange| {
            saved.push(change.clone());
            Ok(())
        };
        let mut stubs = Stubs::new(Duration::from_millis(0));
        let issue = |n| StubChange::Issue {
            lock: Lock([n; 32]),
            stub: issued(1, n.into(), 1000),
        };
        let gc = |ms| StubChange::Gc {
            now: Duration::from_millis(ms),
        };
        stubs.commit(issue(1), &mut save).unwrap();
        stubs.commit(gc(500), &mut save).unwrap(); // nothing to drop: no change
        stubs.commit(gc(5000), &mut save).unwrap();
        assert_eq!(saved.len(), 2);

        let mut rebuilt = Stubs::new(Duration::from_millis(0));
        saved.iter().for_each(|c| rebuilt.apply(c));
        assert_eq!(
            minicbor::to_vec(&rebuilt).unwrap(),
            minicbor::to_vec(&stubs).unwrap()
        );

        // A failed save leaves the stubs as they were.
        let mut fail = |_: &StubChange| Err(io::Error::other("disk full"));
        assert!(stubs.commit(issue(2), &mut fail).is_err());
        assert!(stubs.get(&Lock([2; 32])).is_none());
    }
}
