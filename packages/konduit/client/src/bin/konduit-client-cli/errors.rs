//! Every failure, typed: the lib's ([`konduit_client::Error`]), and what the CLI adds. `main`
//! writes it as one line on stderr (`error: <message>`), the same in every `--fmt`, and exits 1.
//! No hints: what to do about a failure is the docs' business.

use crate::output;
use konduit_client::{
    l1::{self, StageError},
    view::tag_label,
};
use konduit_core::Keytag;
use konduit_tx2::step::Can;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The lib's, with the times it carries made readable.
    #[error("{}", lib_text(.0))]
    Lib(konduit_client::Error),
    /// The config, as loaded.
    #[error("config {files}: {why}")]
    Config { files: String, why: String },
    #[error("config: no cardano table")]
    NoCardano,
    /// Of several adaptors asked, none answered: each, and why.
    #[error("no adaptor answered ({})", list(.0))]
    NoAdaptorAnswered(Vec<(String, String)>),
    /// The state files: locked, unreadable, unwritable.
    #[error("state: {0}")]
    State(String),
    /// Writing the output.
    #[error("output: {0}")]
    Output(String),
    #[cfg(feature = "x402")]
    #[error("x402: {0}")]
    X402(String),
}

impl<E: Into<konduit_client::Error>> From<E> for Error {
    fn from(e: E) -> Self {
        Self::Lib(e.into())
    }
}

impl Error {
    /// A failure of the state files, with its causes.
    pub fn state(e: anyhow::Error) -> Self {
        Self::State(format!("{e:#}"))
    }

    /// A failure to render the output, with its causes.
    pub fn output(e: anyhow::Error) -> Self {
        Self::Output(format!("{e:#}"))
    }
}

fn list(pairs: &[(String, String)]) -> String {
    let all: Vec<String> = pairs.iter().map(|(k, v)| format!("{k}: {v}")).collect();
    all.join("; ")
}

/// The lib's message, with each time it carries as `output::when` writes it.
fn lib_text(e: &konduit_client::Error) -> String {
    let now = output::now_ms();
    match e {
        konduit_client::Error::Stage(StageError::Refused {
            keytag,
            intent,
            stage,
            can,
        }) => {
            let can: Vec<String> = can.iter().map(|c| can_text(c, now)).collect();
            format!(
                "channel {}: can't {}: it is {stage}{}",
                tag(keytag),
                intent.label(),
                match can.is_empty() {
                    true => String::new(),
                    false => format!("; can: {}", can.join(", ")),
                }
            )
        }
        konduit_client::Error::L1(l1::Error::TooEarly { keytag, step, from }) => format!(
            "channel {}: too early to {step}: from {}",
            tag(keytag),
            output::when(u64::from(*from), now)
        ),
        e => e.to_string(),
    }
}

fn tag(keytag: &Keytag) -> String {
    tag_label(&keytag.split().1)
}

/// One thing a channel can do, as an error lists it: `elapse after <when>`, or the step.
fn can_text(can: &Can, now_ms: u64) -> String {
    let after = match can {
        Can::Elapse { after } | Can::Expire { after } => Some(after),
        Can::End { after } => after.as_ref(),
        _ => None,
    };
    let step = l1::can_label(can);
    match after {
        Some(t) => format!("{step} after {}", output::when(u64::from(*t), now_ms)),
        None => step.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use konduit_client::{adaptor, confirm, l1::Intent};
    use konduit_core::{Duration, Tag, VerifyingKey};

    fn keytag() -> Keytag {
        Keytag::new(
            &VerifyingKey::from_bytes([1; 32]),
            &Tag::from(b"demo".to_vec()),
        )
    }

    #[test]
    fn the_libs_failures_read_as_the_lib_writes_them() {
        let e: Error = konduit_client::Error::adaptor_said(
            adaptor::Error::NoReceipt,
            "gateway",
            Some("@demo"),
        )
        .into();
        assert_eq!(
            e.to_string(),
            "adaptor gateway on @demo: squash required: it holds none from us yet"
        );
        let e: Error = confirm::Error::Declined("paid").into();
        assert!(matches!(
            e,
            Error::Lib(konduit_client::Error::Confirm(confirm::Error::Declined(_)))
        ));
    }

    #[test]
    fn a_refused_step_lists_what_it_can_with_times() {
        let now = output::now_ms();
        let e: Error = StageError::Refused {
            keytag: keytag(),
            intent: Intent::Close,
            stage: "Closed".into(),
            can: vec![
                Can::Elapse {
                    after: Duration::from_millis(now + 90_000),
                },
                Can::End { after: None },
            ],
        }
        .into();
        let text = e.to_string();
        assert!(
            text.starts_with("channel @demo: can't close: it is Closed; can: elapse after "),
            "{text}"
        );
        assert!(text.ends_with(", end"), "{text}");
    }

    #[test]
    fn too_early_says_from_when() {
        let from = Duration::from_millis(output::now_ms() + 30_000);
        let e: Error = l1::Error::TooEarly {
            keytag: keytag(),
            step: "elapse",
            from,
        }
        .into();
        assert_eq!(
            e.to_string(),
            format!(
                "channel @demo: too early to elapse: from {}",
                output::when(u64::from(from), output::now_ms())
            )
        );
    }

    #[test]
    fn none_answered_lists_each() {
        let e = Error::NoAdaptorAnswered(vec![
            ("a".into(), "unreachable (refused)".into()),
            ("b".into(), "unreachable (timeout)".into()),
        ]);
        assert_eq!(
            e.to_string(),
            "no adaptor answered (a: unreachable (refused); b: unreachable (timeout))"
        );
    }
}
