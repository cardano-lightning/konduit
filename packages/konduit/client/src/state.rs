//! What a consumer keeps: plain data, loaded and saved by the platform. Part of a
//! [`crate::Ctx`].
//!
//! The [`Stubs`] are the one that matters: each change is handed to the io's `save` *before* it
//! is applied, so a platform can append it durably, and if that fails the operation fails. The
//! [`Cache`], [`History`] and the queue ([`Saved`]) are saved by the platform whenever it likes.

use crate::{
    cache::{Cache, L2Snapshot},
    core::{Keytag, Lock},
    history::{Event, History},
    l2,
    stubs::{Stub, Stubs},
};
use konduit_tx2::Saved;

#[derive(Default)]
pub struct State {
    pub cache: Cache,
    pub history: History,
    /// The L1 queue: what's staged and sent. The user's intent: saved, not rebuilt from the
    /// chain.
    pub queue: Saved,
    /// The stubs of the cheques we've signed.
    pub stubs: Stubs,
}

impl State {
    pub fn log(&mut self, event: Event) {
        self.history.push(l2::now(), event);
    }

    /// Records the cheques the stubs have dropped without our seeing them resolved.
    pub fn note_timeouts(&mut self) {
        let stubs = &self.stubs;
        self.history
            .time_out(l2::now(), |lock| stubs.get(lock).is_some());
    }

    /// Whether the latest squash cached for `keytag` covers `index`.
    pub fn is_squashed(&self, keytag: &Keytag, index: u64) -> bool {
        self.cache
            .snapshot(keytag)
            .and_then(|s| s.l2.as_ref())
            .is_some_and(|l2| l2.squash.is_index_squashed(index))
    }

    /// The live stub that rules out paying `lock` on `keytag`, checked before quoting: one on
    /// another channel, or one its channel's latest cached squash covers. A stub on `keytag`
    /// not yet squashed doesn't: re-signing the same (keytag, index) is a retry, and the
    /// commit's [`Stubs::admit`] still refuses another index.
    pub fn lock_used(&self, keytag: &Keytag, lock: &Lock) -> Option<Stub> {
        self.stubs
            .live_stub(lock, l2::now())
            .filter(|stub| stub.keytag != *keytag || self.is_squashed(&stub.keytag, stub.index))
    }

    pub fn record_l2(&mut self, keytag: &Keytag, standing: &l2::Standing) {
        if let Some(snapshot) = self.cache.snapshot_mut(keytag) {
            snapshot.l2 = Some(L2Snapshot {
                squash: standing.squash.clone(),
                held: standing.held,
                seen_at: l2::now(),
            });
        }
    }
}
