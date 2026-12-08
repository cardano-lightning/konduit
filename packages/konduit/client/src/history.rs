//! What a consumer did and saw: one log of typed events, each numbered and timed.
//!
//! Unlike the [`Cache`](crate::cache::Cache), none of it can be asked again, but nothing
//! depends on it either: losing it loses only the record. It is never switched off: it grows
//! until drained ([`History::drain`], handing the entries over) or pruned ([`History::prune`],
//! [`History::prune_to`]). Sequence numbers are never reused, whatever was drained or pruned.
//! Plain data, saved by the caller whenever suits (`minicbor::to_vec(&history)`).
//!
//! No tx bytes: what is in flight belongs to whoever submits and waits on it.
//!
//! L1 events overlap by txid: a [`Event::Submitted`] and an [`Event::Observed`] with the same
//! `txid` mean ours landed; an `Observed` without one means someone else moved the channel.

use crate::core::{Duration, Hash, Keytag, Lock};
use konduit_core::Stage;
use std::collections::BTreeMap;

/// What a submitted transaction was for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cbor(index_only)]
pub enum TxKind {
    #[n(0)]
    Open,
    #[n(1)]
    Add,
    #[n(2)]
    Close,
    #[n(3)]
    Step,
    /// Staged by hand (`l1 tx`), and submitted as picked.
    #[n(4)]
    Staged,
}

/// A channel's stage on chain, without its payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cbor(index_only)]
pub enum StageKind {
    #[n(0)]
    Opened,
    #[n(1)]
    Closed,
    #[n(2)]
    Responded,
}

impl From<&Stage> for StageKind {
    fn from(stage: &Stage) -> Self {
        match stage {
            Stage::Opened(..) => Self::Opened,
            Stage::Closed(..) => Self::Closed,
            Stage::Responded(..) => Self::Responded,
        }
    }
}

/// How a payment was learned resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cbor(index_only)]
pub enum Via {
    /// The commit's answer carried the secret.
    #[n(0)]
    Commit,
    /// A squash took in the cheque, unlocked.
    #[n(1)]
    Squash,
}

#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Event {
    // ---- L1 ----
    /// We submitted a transaction. `keytags`: the channels of ours it touches.
    #[n(0)]
    Submitted {
        #[n(0)]
        kind: TxKind,
        #[n(1)]
        keytags: Vec<Keytag>,
        #[n(2)]
        txid: Hash<32>,
    },
    /// A scan showed a channel in a new utxo, made by `txid`.
    #[n(1)]
    Observed {
        #[n(0)]
        keytag: Keytag,
        #[n(1)]
        stage: StageKind,
        #[n(2)]
        amount: u64,
        #[n(3)]
        txid: Hash<32>,
    },
    /// The chain no longer shows a channel; `txid` made the last utxo it was seen in.
    #[n(2)]
    Gone {
        #[n(0)]
        keytag: Keytag,
        #[n(1)]
        txid: Hash<32>,
    },
    /// Whoever waited on `txid` gave up on it.
    #[n(3)]
    Dead {
        #[n(0)]
        txid: Hash<32>,
    },

    // ---- L2 ----
    /// We signed a cheque, and the adaptor took it.
    #[n(4)]
    Committed {
        #[n(0)]
        keytag: Keytag,
        #[n(1)]
        rail: String,
        #[n(2)]
        lock: Lock,
        #[n(3)]
        index: u64,
        #[n(4)]
        amount: u64,
        #[n(5)]
        fee: u64,
    },
    #[n(5)]
    Resolved {
        #[n(0)]
        keytag: Keytag,
        #[n(1)]
        lock: Lock,
        #[n(2)]
        via: Via,
    },
    /// The adaptor refused the commit, saying why (`slug`).
    #[n(6)]
    Failed {
        #[n(0)]
        keytag: Keytag,
        #[n(1)]
        lock: Lock,
        #[n(2)]
        slug: String,
    },
    /// We signed a squash: its index and amount, and how many cheques it resolved.
    #[n(7)]
    Squashed {
        #[n(0)]
        keytag: Keytag,
        #[n(1)]
        index: u64,
        #[n(2)]
        amount: u64,
        #[n(3)]
        resolved: u64,
    },
    /// The cheque book dropped the stub of a cheque never seen resolved.
    #[n(8)]
    TimedOut {
        #[n(0)]
        keytag: Keytag,
        #[n(1)]
        lock: Lock,
    },
}

impl Event {
    /// An L1 event (submitted, observed, gone, dead), else L2.
    pub fn is_l1(&self) -> bool {
        matches!(
            self,
            Self::Submitted { .. } | Self::Observed { .. } | Self::Gone { .. } | Self::Dead { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Entry {
    /// Never reused, even after a drain or prune.
    #[n(0)]
    pub seq: u64,
    #[n(1)]
    pub at: Duration,
    #[n(2)]
    pub event: Event,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct History {
    /// The next entry's `seq`.
    #[n(0)]
    next_seq: u64,
    /// Oldest first.
    #[n(1)]
    entries: Vec<Entry>,
    /// Cheques committed and not yet seen resolved or refused, so a stub the book drops can be
    /// told timed out. Survives a drain; bounded by the cheques out.
    #[n(2)]
    #[cfg_attr(feature = "serde", serde(default))]
    pending: BTreeMap<Lock, Keytag>,
}

impl History {
    /// Oldest first.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The `seq` the next entry will get.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Appends `event` at `at`; returns its `seq`.
    pub fn push(&mut self, at: Duration, event: Event) -> u64 {
        match &event {
            Event::Committed { keytag, lock, .. } => {
                self.pending.insert(*lock, keytag.clone());
            }
            Event::Resolved { lock, .. } | Event::Failed { lock, .. } => {
                self.pending.remove(lock);
            }
            _ => {}
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.entries.push(Entry { seq, at, event });
        seq
    }

    /// Records [`Event::TimedOut`] for each cheque committed and not seen resolved whose stub
    /// the cheque book no longer has (`in_book` says false). Returns how many.
    pub fn time_out(&mut self, at: Duration, in_book: impl Fn(&Lock) -> bool) -> usize {
        let gone: Vec<(Lock, Keytag)> = self
            .pending
            .iter()
            .filter(|(lock, _)| !in_book(lock))
            .map(|(lock, keytag)| (*lock, keytag.clone()))
            .collect();
        for (lock, keytag) in &gone {
            self.pending.remove(lock);
            self.push(
                at,
                Event::TimedOut {
                    keytag: keytag.clone(),
                    lock: *lock,
                },
            );
        }
        gone.len()
    }

    /// Hands over every entry, oldest first, and keeps none. Numbering carries on.
    pub fn drain(&mut self) -> Vec<Entry> {
        std::mem::take(&mut self.entries)
    }

    /// Drops entries older than `before`; returns how many went.
    pub fn prune(&mut self, before: Duration) -> usize {
        let was = self.entries.len();
        self.entries.retain(|e| e.at >= before);
        was - self.entries.len()
    }

    /// Keeps only the latest `n` entries; returns how many went.
    pub fn prune_to(&mut self, n: usize) -> usize {
        let drop = self.entries.len().saturating_sub(n);
        self.entries.drain(..drop);
        drop
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keytag(n: u8) -> Keytag {
        Keytag::try_from([vec![1u8; 32], vec![n]].concat()).unwrap()
    }

    fn at(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn dead(n: u8) -> Event {
        Event::Dead {
            txid: Hash::from([n; 32]),
        }
    }

    fn committed(lock: u8) -> Event {
        Event::Committed {
            keytag: keytag(1),
            rail: "konduit".into(),
            lock: Lock([lock; 32]),
            index: 3,
            amount: 9,
            fee: 1,
        }
    }

    #[test]
    fn a_drain_empties_and_numbering_carries_on() {
        let mut history = History::default();
        assert_eq!(history.push(at(1), dead(1)), 0);
        assert_eq!(history.push(at(2), dead(2)), 1);
        let drained = history.drain();
        assert_eq!(drained.iter().map(|e| e.seq).collect::<Vec<_>>(), [0, 1]);
        assert!(history.is_empty());
        assert!(history.drain().is_empty());
        assert_eq!(history.push(at(3), dead(3)), 2);
    }

    #[test]
    fn prune_bounds_by_time_and_by_count() {
        let mut history = History::default();
        for ms in [1, 5, 9, 13] {
            history.push(at(ms), dead(ms as u8));
        }
        assert_eq!(history.prune(at(6)), 2);
        assert_eq!(history.prune(at(6)), 0);
        assert_eq!(
            history.entries().iter().map(|e| e.seq).collect::<Vec<_>>(),
            [2, 3]
        );

        assert_eq!(history.prune_to(5), 0);
        assert_eq!(history.prune_to(1), 1);
        assert_eq!(history.entries()[0].seq, 3);
        assert_eq!(history.prune_to(0), 1);
        assert!(history.is_empty());
        assert_eq!(history.push(at(20), dead(0)), 4, "no seq reused");
    }

    #[test]
    fn only_unresolved_cheques_time_out() {
        let mut history = History::default();
        for lock in [1, 2, 3] {
            history.push(at(1), committed(lock));
        }
        history.push(
            at(2),
            Event::Resolved {
                keytag: keytag(1),
                lock: Lock([1; 32]),
                via: Via::Commit,
            },
        );
        history.drain();
        // The book has dropped 1 and 2, kept 3. 1 was resolved: only 2 timed out.
        assert_eq!(history.time_out(at(3), |l| *l == Lock([3; 32])), 1);
        assert_eq!(
            history.entries()[0].event,
            Event::TimedOut {
                keytag: keytag(1),
                lock: Lock([2; 32])
            }
        );
        assert_eq!(history.time_out(at(4), |l| *l == Lock([3; 32])), 0);
    }

    #[test]
    fn a_history_round_trips_through_cbor() {
        let mut history = History::default();
        history.push(at(3), committed(2));
        history.push(
            at(4),
            Event::Submitted {
                kind: TxKind::Staged,
                keytags: vec![keytag(1), keytag(2)],
                txid: Hash::from([5; 32]),
            },
        );
        history.prune_to(1);
        let bytes = minicbor::to_vec(&history).unwrap();
        let back: History = minicbor::decode(&bytes).unwrap();
        assert_eq!(back, history);
        assert_eq!(minicbor::to_vec(&back).unwrap(), bytes);
    }

    /// One of every event, and a cheque pending.
    #[cfg(feature = "serde")]
    fn every_event() -> History {
        let txid = Hash::from([5; 32]);
        let lock = Lock([2; 32]);
        let mut history = History::default();
        for event in [
            Event::Submitted {
                kind: TxKind::Staged,
                keytags: vec![keytag(1), keytag(2)],
                txid,
            },
            Event::Observed {
                keytag: keytag(1),
                stage: StageKind::Responded,
                amount: 10,
                txid,
            },
            Event::Gone {
                keytag: keytag(1),
                txid,
            },
            dead(4),
            committed(1),
            committed(2),
            Event::Resolved {
                keytag: keytag(1),
                lock: Lock([1; 32]),
                via: Via::Squash,
            },
            Event::Failed {
                keytag: keytag(1),
                lock,
                slug: "unroutable".into(),
            },
            Event::Squashed {
                keytag: keytag(1),
                index: 4,
                amount: 9,
                resolved: 1,
            },
            Event::TimedOut {
                keytag: keytag(1),
                lock,
            },
        ] {
            history.push(at(7), event);
        }
        history.push(at(8), committed(3));
        history
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_history_round_trips_through_json() {
        let history = every_event();
        let json = serde_json::to_string(&history).unwrap();
        assert_eq!(serde_json::from_str::<History>(&json).unwrap(), history);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_history_round_trips_through_toml() {
        let history = every_event();
        let text = toml::to_string(&history).unwrap();
        // The entries are an array of tables.
        assert!(text.contains("[[entries]]"), "{text}");
        assert_eq!(toml::from_str::<History>(&text).unwrap(), history);

        // An empty one too: no entries, nothing pending.
        let empty = History::default();
        let text = toml::to_string(&empty).unwrap();
        assert_eq!(toml::from_str::<History>(&text).unwrap(), empty);
    }

    /// TOML integers are i64: an amount up to `i64::MAX` is safe in TOML; JSON takes any u64.
    #[cfg(feature = "serde")]
    #[test]
    fn toml_takes_amounts_up_to_i64_max() {
        let observed = |amount| {
            let mut history = History::default();
            history.push(
                at(1),
                Event::Observed {
                    keytag: keytag(1),
                    stage: StageKind::Opened,
                    amount,
                    txid: Hash::from([5; 32]),
                },
            );
            history
        };
        let max = observed(i64::MAX as u64);
        let text = toml::to_string(&max).unwrap();
        assert_eq!(toml::from_str::<History>(&text).unwrap(), max);
        // One past it, the `toml` crate (0.9) is lenient both ways, but what it writes is out
        // of the TOML spec (integers are i64), so other readers may refuse the file.
        let text = toml::to_string(&observed(i64::MAX as u64 + 1)).unwrap();
        let past = (i64::MAX as u64 + 1).to_string();
        assert!(text.contains(&format!("amount = {past}")), "{text}");
        assert!(past.parse::<i64>().is_err());
        // JSON has no such limit.
        let over = observed(u64::MAX);
        let json = serde_json::to_string(&over).unwrap();
        assert_eq!(serde_json::from_str::<History>(&json).unwrap(), over);
    }
}
