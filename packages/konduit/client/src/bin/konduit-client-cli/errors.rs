//! Every failure, typed: one variant per kind, its message by `thiserror`. `main` writes it as
//! one line on stderr (`error: <message>`), the same in every `--fmt`, and exits 1. No hints:
//! what to do about a failure is the docs' business.

use crate::resolve;
use konduit_client::adaptor;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A key, adaptor or channel that can't be chosen.
    #[error(transparent)]
    Select(#[from] resolve::Error),
    /// The config, as loaded.
    #[error("config {files}: {cause}")]
    Config { files: String, cause: Cause },
    /// The chain backend.
    #[error("chain: {0}")]
    Chain(Cause),
    /// A named adaptor, about one of our channels or not.
    #[error("adaptor {name}{}: {error}", on.as_deref().map(|t| format!(" on {t}")).unwrap_or_default())]
    Adaptor {
        name: String,
        /// The channel's tag, as `--tag` takes it.
        on: Option<String>,
        error: adaptor::Error,
    },
    /// The payee asked for an invoice.
    #[error("payee {url}: {cause}")]
    Payee { url: String, cause: Cause },
    /// A step the channel's stage can't take: why, and what it can do instead (facts about
    /// the channel, not advice).
    #[error(
        "channel {tag}: can't {step}: it is {stage}{}",
        if can.is_empty() { String::new() } else { format!("; can: {}", can.join(", ")) }
    )]
    Step {
        tag: String,
        step: &'static str,
        stage: String,
        can: Vec<String>,
    },
    /// The invoice's lock is already on a live cheque.
    #[error(transparent)]
    LockUsed(#[from] konduit_client::pay::LockUsed),
    /// A no at a prompt (a script must not take nothing for success), or no way to ask.
    #[error(transparent)]
    Confirm(#[from] konduit_client::confirm::Error),
    /// Anything else, as it came.
    #[error("{0}")]
    Other(Cause),
}

impl From<anyhow::Error> for Error {
    /// The lib's typed failures by their type; anything else as it came.
    fn from(e: anyhow::Error) -> Self {
        let e = match e.downcast::<konduit_client::confirm::Error>() {
            Ok(e) => return Self::Confirm(e),
            Err(e) => e,
        };
        match e.downcast::<konduit_client::pay::LockUsed>() {
            Ok(e) => Self::LockUsed(e),
            Err(e) => Self::Other(Cause(e)),
        }
    }
}

/// A command's result: its value, or one of these.
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// A failure of the library, asking adaptor `name` (if one was asked) about channel `on`
    /// (if any): the adaptor's, if it was the adaptor's, else as it came.
    pub fn lib(e: anyhow::Error, name: Option<&str>, on: Option<&str>) -> Self {
        match (adaptor::Error::of(&e), name) {
            (Some(error), Some(name)) => Self::Adaptor {
                name: name.to_string(),
                on: on.map(str::to_string),
                error: error.clone(),
            },
            _ => Self::from(e),
        }
    }

    pub fn chain(e: anyhow::Error) -> Self {
        Self::Chain(Cause(e))
    }
}

/// An error and its causes, as one line: the library's own labels dropped, and a cause the one
/// before already says left out.
#[derive(Debug)]
pub struct Cause(pub anyhow::Error);

/// What the http client calls its errors: nothing to a person.
const LABELS: &[&str] = &[
    "Transport error",
    "reqwest error",
    "Encode error",
    "Decode error",
    "HTTP error",
];

impl std::fmt::Display for Cause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut shown: Vec<String> = Vec::new();
        for cause in self.0.chain() {
            let text = cause.to_string();
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if text.is_empty()
                || LABELS.contains(&text.as_str())
                || shown.last().is_some_and(|last| last.contains(&text))
            {
                continue;
            }
            shown.push(text);
        }
        f.write_str(&shown.join(": "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    #[test]
    fn a_cause_drops_labels_and_repeats() {
        let e = anyhow!("Connection refused (os error 111)")
            .context("tcp connect error: Connection refused (os error 111)")
            .context("reqwest error")
            .context("Transport error")
            .context("asking for an invoice");
        assert_eq!(
            Cause(e).to_string(),
            "asking for an invoice: tcp connect error: Connection refused (os error 111)"
        );
        assert_eq!(Cause(anyhow!("a\n  b")).to_string(), "a b");
    }

    #[test]
    fn an_adaptors_failure_names_it_and_the_channel() {
        let e: anyhow::Error = adaptor::Error::NoReceipt.into();
        let e = Error::lib(e.context("quote"), Some("gateway"), Some("@demo"));
        assert_eq!(
            e.to_string(),
            "adaptor gateway on @demo: squash required: it holds none from us yet"
        );
        let e: anyhow::Error = adaptor::Error::Unreachable("connection refused".into()).into();
        assert_eq!(
            Error::lib(e, Some("merchant"), None).to_string(),
            "adaptor merchant: unreachable (connection refused)"
        );
        // Not the adaptor's: as it came.
        let e = Error::lib(anyhow!("current squash does not verify"), Some("g"), None);
        assert_eq!(e.to_string(), "current squash does not verify");
    }

    #[test]
    fn the_libs_typed_failures_keep_their_type() {
        let e: anyhow::Error = konduit_client::confirm::Error::Declined("paid").into();
        assert!(matches!(Error::lib(e, Some("g"), None), Error::Confirm(_)));
    }
}
