//! What a session reports, ready to show: channels named by key, tag and adaptor, and the L1
//! queue as entries on them. Serialisable (feature `serde`), so a caller renders these as they
//! are.

use crate::core::{Keytag, Tag};
use konduit_tx2::step::Want;

/// One of our channels, as a person names it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct ChannelRef {
    pub keytag: Keytag,
    /// `@text` if printable, else hex.
    pub tag: String,
    /// Its key's name, or `?`.
    pub key: String,
    /// Its adaptor's name, `unknown <key prefix>`, `ambiguous`, or `?` (not known yet).
    pub adaptor: String,
}

/// A tag as a person writes it: `@text` if printable UTF-8, else hex.
pub fn tag_label(tag: &Tag) -> String {
    match std::str::from_utf8(tag.as_ref()) {
        Ok(s) if !s.is_empty() && !s.chars().any(char::is_control) => format!("@{s}"),
        _ => tag.to_string(),
    }
}

/// Something queued, sent or kept on L1: a step on a channel, or an open.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Entry {
    pub channel: ChannelRef,
    #[cfg_attr(feature = "serde", serde(flatten))]
    pub step: Step,
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Step {
    /// Lovelace locked.
    Open {
        amount: u64,
    },
    Want(Want),
}

/// Queued, but not going in a tx now, and why.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Kept {
    #[cfg_attr(feature = "serde", serde(flatten))]
    pub entry: Entry,
    pub why: String,
}

/// A tx sent from the queue, not yet seen landing.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Sent {
    pub txid: String,
    pub carried: Vec<Entry>,
}

/// The queue: what's staged, and what's sent and not yet landed.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct QueueView {
    pub queued: Vec<Entry>,
    pub in_flight: Vec<Sent>,
}

/// What a submit would send, and what stays queued.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Preview {
    pub send: Vec<Entry>,
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty"))]
    pub kept: Vec<Kept>,
}

/// A tx submitted from the queue (not yet landed).
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Submitted {
    pub txid: String,
    pub carried: Vec<Entry>,
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty"))]
    pub kept: Vec<Kept>,
}

/// What `unqueue` took out: staged entries dropped, sent txs forgotten.
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Unqueued {
    pub dropped: Vec<Entry>,
    pub forgot: Vec<String>,
}
