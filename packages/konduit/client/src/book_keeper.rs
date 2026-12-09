//! The book keeper: a record of the locked cheques this consumer has signed.
//!
//! A lock identifies a payment. A consumer must never end up paying one lock
//! twice, whether over the same channel (another index), or over another
//! channel entirely (another adaptor). The client is stateless, so the book is
//! handed in: the caller decides where it lives, the client decides what it
//! means.
//!
//! The one thing allowed to share a lock is a *replacement*: the same channel
//! and the same index, i.e. the same cheque, re-signed (a retry, say).
//!
//! A book never reads a clock: every time-dependent method is handed `now`,
//! so callers (and tests) own time, and wasm and native agree on it.
//!
//! # Data and keeper
//!
//! [`ChequeBook`] is plain data (minicbor, and serde with the `serde` feature), so
//! encode it however suits: `minicbor::to_vec(&book)`, `minicbor::decode(&bytes)`.
//! [`BookKeeper`] is the stateful instance: it owns a book and, via
//! [`BookKeeper::on_change`], hands the new bytes to the platform on every change,
//! *before* the cheque it guards is sent, so a crash can't lose a payment that went out.

use crate::core::{Duration, Keytag, Lock};
use anyhow::{Result, anyhow};
use std::{collections::BTreeMap, fmt, ops::Deref};

/// How long past a cheque's own timeout a book keeps it by default. Absorbs clock skew between
/// consumer and adaptor, and an adaptor holding on to a cheque a little longer than strictly
/// needed.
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
    /// The cheque's own timeout. The book keeps the stub a grace period past it.
    #[n(2)]
    pub timeout: Duration,
}

/// The data: the stubs of every lock signed and still on record, and how long past its timeout
/// each is kept. No I/O, no clock.
#[derive(Debug, Clone, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ChequeBook {
    #[n(0)]
    grace: Duration,
    #[n(1)]
    stubs: BTreeMap<Lock, Stub>,
}

impl Default for ChequeBook {
    fn default() -> Self {
        Self::new(default_grace())
    }
}

impl ChequeBook {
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
    pub fn admit(&self, lock: &Lock, keytag: &Keytag, index: u64, now: Duration) -> Result<()> {
        match self.get(lock).filter(|prior| self.live(prior, now)) {
            Some(prior) if prior.keytag != *keytag || prior.index != index => Err(anyhow!(
                "lock {lock:?} is already committed on channel {} at index {}; refusing to \
                 sign it again on channel {keytag} at index {index}",
                prior.keytag,
                prior.index,
            )),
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
}

/// One step of a [`ChequeBook`]. Small, so saving it is an append, not a rewrite.
#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
pub enum BookChange {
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

impl ChequeBook {
    /// Pure and deterministic: a book is the fold of its changes.
    pub fn apply(&mut self, change: &BookChange) {
        match change {
            BookChange::Issue { lock, stub } => self.record(*lock, stub.clone()),
            BookChange::Gc { now } => {
                self.gc(*now);
            }
        }
    }
}

type OnChange = Box<dyn FnMut(&BookChange) -> Result<()>>;

/// The stateful instance: a [`ChequeBook`] plus the means to keep it saved.
///
/// Reads go straight through (`Deref`); writes go through the keeper. Each
/// write is handed to `on_change` *before* it is applied, so if saving fails
/// the book is unchanged and the caller must not send the cheque.
#[derive(Default)]
pub struct BookKeeper {
    book: ChequeBook,
    on_change: Option<OnChange>,
}

impl fmt::Debug for BookKeeper {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BookKeeper")
            .field("book", &self.book)
            .finish_non_exhaustive()
    }
}

impl Deref for BookKeeper {
    type Target = ChequeBook;
    fn deref(&self) -> &ChequeBook {
        &self.book
    }
}

impl BookKeeper {
    pub fn new(book: ChequeBook) -> Self {
        Self {
            book,
            on_change: None,
        }
    }

    /// Called with each [`BookChange`] before it is applied. Append it somewhere durable.
    /// Now and then, save a snapshot (`minicbor::to_vec(&*keeper)`) and start the log afresh.
    pub fn on_change(&mut self, f: impl FnMut(&BookChange) -> Result<()> + 'static) {
        self.on_change = Some(Box::new(f));
    }

    pub fn record(&mut self, lock: Lock, stub: Stub) -> Result<()> {
        self.commit(BookChange::Issue { lock, stub })
    }

    pub fn gc(&mut self, now: Duration) -> Result<()> {
        if self.book.has_expired(now) {
            self.commit(BookChange::Gc { now })?;
        }
        Ok(())
    }

    fn commit(&mut self, change: BookChange) -> Result<()> {
        if let Some(f) = self.on_change.as_mut() {
            f(&change)?;
        }
        self.book.apply(&change);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};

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
        let mut book = ChequeBook::new(Duration::from_millis(0));
        assert!(book.admit(&lock, &keytag(1), 3, now).is_ok());
        book.record(lock, issued(1, 3, 1000));

        assert!(book.admit(&lock, &keytag(1), 3, now).is_ok(), "same cheque");
        assert!(book.admit(&lock, &keytag(1), 4, now).is_err(), "new index");
        assert!(
            book.admit(&lock, &keytag(2), 3, now).is_err(),
            "other channel"
        );
    }

    #[test]
    fn a_stub_is_live_until_its_timeout_and_grace() {
        let lock = Lock([7; 32]);
        let mut book = ChequeBook::new(Duration::from_millis(10));
        assert_eq!(book.live_stub(&lock, Duration::from_millis(0)), None);
        book.record(lock, issued(1, 3, 1000));
        assert_eq!(
            book.live_stub(&lock, Duration::from_millis(1009)),
            Some(issued(1, 3, 1000))
        );
        assert_eq!(book.live_stub(&lock, Duration::from_millis(1010)), None);
    }

    #[test]
    fn forgotten_after_gc() {
        let lock = Lock([7; 32]);
        let mut book = ChequeBook::new(Duration::from_millis(0));
        book.record(lock, issued(1, 3, 1000));
        let later = Duration::from_millis(1000);
        assert!(book.admit(&lock, &keytag(2), 9, later).is_ok());
        assert!(!book.expects(&lock, &keytag(1), 3, later));
        assert_eq!(book.gc(later), 1);
        assert!(book.get(&lock).is_none());
    }

    #[test]
    fn cbor_round_trip() {
        let mut book = ChequeBook::new(Duration::from_millis(0));
        book.record(Lock([1; 32]), issued(1, 3, 1000));
        book.record(Lock([2; 32]), issued(2, 5, 2000));
        let bytes = minicbor::to_vec(&book).unwrap();
        let back: ChequeBook = minicbor::decode(&bytes).unwrap();
        assert_eq!(back.get(&Lock([2; 32])), book.get(&Lock([2; 32])));
        assert_eq!(minicbor::to_vec(&back).unwrap(), bytes);
        assert!(minicbor::decode::<ChequeBook>(&[0x80]).is_err());
    }

    #[test]
    fn keeper_saves_each_change_and_replay_rebuilds_the_book() {
        let saved = Rc::new(RefCell::new(Vec::<BookChange>::new()));
        let sink = saved.clone();
        let mut keeper = BookKeeper::new(ChequeBook::new(Duration::from_millis(0)));
        keeper.on_change(move |change| {
            sink.borrow_mut().push(change.clone());
            Ok(())
        });
        keeper.record(Lock([1; 32]), issued(1, 3, 1000)).unwrap();
        keeper.gc(Duration::from_millis(500)).unwrap(); // nothing to drop: no change
        keeper.gc(Duration::from_millis(5000)).unwrap();
        assert_eq!(saved.borrow().len(), 2);

        let mut rebuilt = ChequeBook::new(Duration::from_millis(0));
        saved.borrow().iter().for_each(|c| rebuilt.apply(c));
        assert_eq!(
            minicbor::to_vec(&rebuilt).unwrap(),
            minicbor::to_vec(&*keeper).unwrap()
        );

        // A failed save leaves the book as it was.
        keeper.on_change(|_| Err(anyhow!("disk full")));
        assert!(keeper.record(Lock([2; 32]), issued(1, 4, 1000)).is_err());
        assert!(keeper.get(&Lock([2; 32])).is_none());
    }
}
