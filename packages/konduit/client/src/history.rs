//! What a consumer did and saw: activity logs, for people to read.
//!
//! Unlike the [`Cache`](crate::cache::Cache), none of it can be asked again, but nothing
//! depends on it either: losing it loses only the record. It grows until dropped
//! ([`History::gc`]). Plain data, mutated directly, and saved by the caller whenever suits
//! (`minicbor::to_vec(&history)`).

use crate::core::{Duration, Keytag, Lock};

#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub enum L1Event {
    /// We submitted a transaction.
    #[n(0)]
    Submitted {
        #[n(0)]
        kind: String,
        #[n(1)]
        tx: String,
    },
    /// A scan showed a channel in a new stage, or with a new amount.
    #[n(1)]
    Observed {
        #[n(0)]
        keytag: Keytag,
        #[n(1)]
        stage: String,
        #[n(2)]
        amount: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub enum L2Event {
    #[n(0)]
    Info {
        #[n(0)]
        url: String,
    },
    #[n(1)]
    Quote {
        #[n(0)]
        keytag: Keytag,
        #[n(1)]
        rail: String,
        #[n(2)]
        amount: u64,
        #[n(3)]
        fee: u64,
    },
    /// We signed a cheque, and handed it over.
    #[n(2)]
    Commit {
        #[n(0)]
        keytag: Keytag,
        #[n(1)]
        rail: String,
        #[n(2)]
        lock: Lock,
        #[n(3)]
        amount: u64,
    },
    #[n(3)]
    Squash {
        #[n(0)]
        keytag: Keytag,
        #[n(1)]
        squashed: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct L1Entry {
    #[n(0)]
    pub at: Duration,
    #[n(1)]
    pub event: L1Event,
}

#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct L2Entry {
    #[n(0)]
    pub at: Duration,
    #[n(1)]
    pub event: L2Event,
}

#[derive(Debug, Clone, Default, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct History {
    #[n(0)]
    l1: Vec<L1Entry>,
    #[n(1)]
    l2: Vec<L2Entry>,
}

impl History {
    pub fn l1_log(&self) -> &[L1Entry] {
        &self.l1
    }

    pub fn l2_log(&self) -> &[L2Entry] {
        &self.l2
    }

    pub fn push_l1(&mut self, entry: L1Entry) {
        self.l1.push(entry);
    }

    pub fn push_l2(&mut self, entry: L2Entry) {
        self.l2.push(entry);
    }

    /// Drops log entries older than `before`; returns how many went.
    pub fn gc(&mut self, before: Duration) -> usize {
        let was = self.l1.len() + self.l2.len();
        self.l1.retain(|e| e.at >= before);
        self.l2.retain(|e| e.at >= before);
        was - self.l1.len() - self.l2.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keytag(n: u8) -> Keytag {
        Keytag::try_from([vec![1u8; 32], vec![n]].concat()).unwrap()
    }

    #[test]
    fn gc_drops_only_old_log_entries_and_counts_them() {
        let mut history = History::default();
        for at in [1, 5, 9] {
            history.push_l1(L1Entry {
                at: Duration::from_millis(at),
                event: L1Event::Submitted {
                    kind: "open".into(),
                    tx: "t".into(),
                },
            });
            history.push_l2(L2Entry {
                at: Duration::from_millis(at),
                event: L2Event::Info { url: "u".into() },
            });
        }
        assert_eq!(history.gc(Duration::from_millis(6)), 4);
        assert_eq!(history.l1_log().len(), 1);
        assert_eq!(history.l2_log().len(), 1);
        assert_eq!(history.gc(Duration::from_millis(6)), 0);
    }

    #[test]
    fn a_history_round_trips_through_cbor() {
        let mut history = History::default();
        history.push_l2(L2Entry {
            at: Duration::from_millis(3),
            event: L2Event::Commit {
                keytag: keytag(1),
                rail: "konduit".into(),
                lock: Lock([2; 32]),
                amount: 9,
            },
        });
        let bytes = minicbor::to_vec(&history).unwrap();
        let back: History = minicbor::decode(&bytes).unwrap();
        assert_eq!(minicbor::to_vec(&back).unwrap(), bytes);
        assert_eq!(back.l2_log(), history.l2_log());
    }
}
