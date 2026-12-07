//! One subscriber for every binary. Libraries emit `tracing` events; a binary calls [`init`]
//! first thing.
//!
//! Each event is one line on stderr. Off a terminal it is one JSON object
//! (`{"timestamp","level","target","event","fields","spans"}`); on a terminal it is rendered
//! for people (`<time> <LEVEL> <event> k=v .. [span k=v > span k=v]`). `event` is the message,
//! which by convention is a fixed name, not prose. Field values stay flat and typed: numbers
//! and bools as such, everything else as its text. Nothing is parsed back out of a string.
//!
//! Environment:
//! - `RUST_LOG`: the filter; `init`'s argument applies when it is unset.
//! - `LOG_FORMAT`: `json` or `text`, overriding the terminal check.
//! - `NO_COLOR`, `FORCE_COLOR`: text is coloured on a terminal or with `FORCE_COLOR`, never with
//!   `NO_COLOR`. JSON is never coloured.

use std::io::IsTerminal;

use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

pub mod line;

pub use line::{Format, Layer};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("LOG_FORMAT={0:?}: expected json or text")]
    Format(String),
    #[error("RUST_LOG={value:?}: {source}")]
    Filter {
        value: String,
        source: tracing_subscriber::filter::ParseError,
    },
    #[error("default filter {value:?}: {source}")]
    Default {
        value: String,
        source: tracing_subscriber::filter::ParseError,
    },
    #[error("a global subscriber is already set: {0}")]
    Init(#[from] tracing_subscriber::util::TryInitError),
}

/// How lines are written, from the environment and whether stderr is a terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    pub format: Format,
    pub ansi: bool,
}

impl Style {
    pub fn from_env() -> Result<Self, Error> {
        let tty = std::io::stderr().is_terminal();
        let format = std::env::var("LOG_FORMAT").ok();
        let set = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
        Self::new(format.as_deref(), tty, set("NO_COLOR"), set("FORCE_COLOR"))
    }

    fn new(
        format: Option<&str>,
        tty: bool,
        no_color: bool,
        force_color: bool,
    ) -> Result<Self, Error> {
        let format = match format {
            Some("json") => Format::Json,
            Some("text") => Format::Text,
            Some(other) => return Err(Error::Format(other.to_owned())),
            None if tty => Format::Text,
            None => Format::Json,
        };
        let ansi = format == Format::Text && (tty || force_color) && !no_color;
        Ok(Self { format, ansi })
    }
}

/// Install the global subscriber, or panic. `default` is the filter when `RUST_LOG` is unset,
/// e.g. `"konduit_server=info,warn"`.
pub fn init(default: &str) {
    if let Err(e) = try_init(default) {
        panic!("telemetry: {e}");
    }
}

/// [`init`], returning what went wrong instead.
pub fn try_init(default: &str) -> Result<(), Error> {
    let filter = match std::env::var("RUST_LOG") {
        Ok(value) if !value.is_empty() => EnvFilter::builder()
            .parse(&value)
            .map_err(|source| Error::Filter { value, source })?,
        _ => EnvFilter::builder()
            .parse(default)
            .map_err(|source| Error::Default {
                value: default.to_owned(),
                source,
            })?,
    };
    let style = Style::from_env()?;
    tracing_subscriber::registry()
        .with(filter)
        .with(Layer::new(style.format, style.ansi, std::io::stderr))
        .try_init()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_follows_tty_unless_told() {
        let style = |f, tty, no, force| Style::new(f, tty, no, force).unwrap();
        assert_eq!(
            style(None, true, false, false),
            Style {
                format: Format::Text,
                ansi: true
            }
        );
        assert_eq!(
            style(None, false, false, false),
            Style {
                format: Format::Json,
                ansi: false
            }
        );
        assert_eq!(
            style(Some("text"), false, false, false),
            Style {
                format: Format::Text,
                ansi: false
            }
        );
        assert_eq!(
            style(Some("text"), false, false, true),
            Style {
                format: Format::Text,
                ansi: true
            }
        );
        assert_eq!(
            style(None, true, true, true),
            Style {
                format: Format::Text,
                ansi: false
            }
        );
        assert_eq!(
            style(Some("json"), true, false, true),
            Style {
                format: Format::Json,
                ansi: false
            }
        );
        assert!(Style::new(Some("pretty"), true, false, false).is_err());
    }
}
