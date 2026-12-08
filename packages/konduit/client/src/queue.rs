//! What the user has queued for L1, kept between runs: steps on our channels, channels to
//! open, and the txs submitted from it that the chain hasn't shown landing yet.
//!
//! Queueing signs and submits nothing; [`crate::session::Session::submit_queued`] does, and
//! only what is queued. (Subbit's lifecycle, cut down: a submitted batch stays in flight until
//! a scan of the chain shows it landed, and its channels aren't picked again meanwhile. A tx
//! that never lands stays in flight until it is forgotten.)

use crate::{
    core::{Hash, Keytag},
    l1::Intent,
};
use konduit_core::VerifyingKey;
use std::collections::BTreeMap;

/// A channel to open, on the terms its adaptor stated when it was queued.
#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Open {
    /// The adaptor's url.
    #[n(0)]
    pub adaptor: String,
    #[n(1)]
    pub adaptor_key: VerifyingKey,
    #[n(2)]
    pub close_period_ms: u64,
    /// Lovelace.
    #[n(3)]
    pub amount: u64,
}

/// A tx submitted from the queue, not yet seen landing.
#[derive(Debug, Clone, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InFlight {
    #[n(0)]
    pub txid: Hash<32>,
    /// What it carried.
    #[n(1)]
    pub steps: BTreeMap<Keytag, Intent>,
    #[n(2)]
    pub opens: BTreeMap<Keytag, Open>,
}

impl InFlight {
    pub fn keytags(&self) -> impl Iterator<Item = &Keytag> {
        self.steps.keys().chain(self.opens.keys())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, minicbor::Encode, minicbor::Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Queued {
    /// At most one step per channel: queueing another replaces it.
    #[n(0)]
    #[cfg_attr(feature = "serde", serde(default))]
    pub steps: BTreeMap<Keytag, Intent>,
    #[n(1)]
    #[cfg_attr(feature = "serde", serde(default))]
    pub opens: BTreeMap<Keytag, Open>,
    #[n(2)]
    #[cfg_attr(feature = "serde", serde(default))]
    pub in_flight: Vec<InFlight>,
}

impl Queued {
    /// Nothing staged (in-flight txs aside).
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty() && self.opens.is_empty()
    }

    /// The in-flight tx that touches `keytag`, if any.
    pub fn busy(&self, keytag: &Keytag) -> Option<&InFlight> {
        self.in_flight
            .iter()
            .find(|f| f.keytags().any(|k| k == keytag))
    }

    /// Drops what's queued for `keytag` (a step or an open); true if there was something.
    pub fn drop_channel(&mut self, keytag: &Keytag) -> bool {
        let step = self.steps.remove(keytag).is_some();
        let open = self.opens.remove(keytag).is_some();
        step || open
    }

    /// Forgets the in-flight tx `txid`; true if there was one.
    pub fn forget(&mut self, txid: &Hash<32>) -> bool {
        let before = self.in_flight.len();
        self.in_flight.retain(|f| &f.txid != txid);
        self.in_flight.len() != before
    }

    /// Drops every in-flight tx `landed` says the chain shows, and returns them.
    pub fn settle(&mut self, landed: impl Fn(&InFlight) -> bool) -> Vec<InFlight> {
        let (done, left) = std::mem::take(&mut self.in_flight)
            .into_iter()
            .partition(|f| landed(f));
        self.in_flight = left;
        done
    }
}
