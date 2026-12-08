//! The state files (`[state] cheque_book`, `cache`, `history`, `queue`) and their formats.
//!
//! A file's format follows its path's extension: `.json` and `.toml` are JSON and TOML (with
//! the `human` feature; without it they are refused, never misread), anything else is CBOR, as
//! every state file was before. A file is written back in the format it was read in.

use crate::{config, store};
use anyhow::{Context, Result, bail};
use konduit_client::{book_keeper::ChequeBook, cache::Cache, history::History, queue::Queued};
use minicbor::{Decode, Encode};
use serde::{Serialize, de::DeserializeOwned};
use std::{fmt, path::Path};

/// What a state file can hold: CBOR always, and serde for JSON and TOML.
pub trait Stored: Encode<()> + for<'b> Decode<'b, ()> + Serialize + DeserializeOwned {}
impl<T: Encode<()> + for<'b> Decode<'b, ()> + Serialize + DeserializeOwned> Stored for T {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    Json,
    Toml,
    Cbor,
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Format::Json => "json",
            Format::Toml => "toml",
            Format::Cbor => "cbor",
        })
    }
}

impl Format {
    /// The format of the file at `path`, by its extension; refused if this build can't write it.
    pub fn of(path: &Path) -> Result<Self> {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let format = if ext.eq_ignore_ascii_case("json") {
            Format::Json
        } else if ext.eq_ignore_ascii_case("toml") {
            Format::Toml
        } else {
            Format::Cbor
        };
        format
            .available()
            .with_context(|| format!("state file {}", path.display()))?;
        Ok(format)
    }

    /// Can this build read and write it?
    pub fn available(self) -> Result<()> {
        if self == Format::Cbor || cfg!(feature = "human") {
            Ok(())
        } else {
            bail!(
                "{self} needs the `human` feature, which this build lacks: use a `.cbor` path, or build with `--features human`"
            )
        }
    }
}

pub fn decode<T: Stored>(format: Format, bytes: &[u8]) -> Result<T> {
    format.available()?;
    Ok(match format {
        Format::Cbor => minicbor::decode(bytes)?,
        #[cfg(feature = "human")]
        Format::Json => serde_json::from_slice(bytes)?,
        #[cfg(feature = "human")]
        Format::Toml => toml::from_slice(bytes)?,
        #[cfg(not(feature = "human"))]
        Format::Json | Format::Toml => unreachable!("refused above"),
    })
}

pub fn encode<T: Stored>(format: Format, value: &T) -> Result<Vec<u8>> {
    format.available()?;
    Ok(match format {
        Format::Cbor => minicbor::to_vec(value).map_err(|e| anyhow::anyhow!("{e}"))?,
        #[cfg(feature = "human")]
        Format::Json => {
            let mut bytes = serde_json::to_vec_pretty(value)?;
            bytes.push(b'\n');
            bytes
        }
        #[cfg(feature = "human")]
        Format::Toml => {
            toml_range(&serde_json::to_value(value)?, &mut String::new())?;
            toml::to_string(value)?.into_bytes()
        }
        #[cfg(not(feature = "human"))]
        Format::Json | Format::Toml => unreachable!("refused above"),
    })
}

/// TOML integers are i64. The `toml` crate writes a larger u64 anyway, out of spec, so other
/// readers may refuse the file: refuse it here instead, naming the field.
#[cfg(feature = "human")]
fn toml_range(value: &serde_json::Value, at: &mut String) -> Result<()> {
    use serde_json::Value;
    match value {
        Value::Number(n) if n.is_u64() && n.as_i64().is_none() => {
            bail!("{n} at `{at}` is past TOML's integer range (i64): use a `.json` or `.cbor` path")
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                let len = at.len();
                at.push_str(&format!("[{i}]"));
                toml_range(item, at)?;
                at.truncate(len);
            }
        }
        Value::Object(fields) => {
            for (key, item) in fields {
                let len = at.len();
                if !at.is_empty() {
                    at.push('.');
                }
                at.push_str(key);
                toml_range(item, at)?;
                at.truncate(len);
            }
        }
        _ => {}
    }
    Ok(())
}

#[derive(Debug, clap::Subcommand)]
pub enum StateCmd {
    /// Write a state file to stdout, in any format. Changes nothing.
    ///
    /// The file as the client would load it: the cheque book with its journal replayed, a
    /// missing file as empty. `--fmt` doesn't apply. CBOR is refused on a terminal.
    Dump {
        /// Which file, as `[state]` names it.
        which: Which,
        /// The format written.
        #[arg(long)]
        to: Format,
    },
    /// Drop history entries older than so many days.
    Prune {
        #[arg(long, default_value_t = 30)]
        older_than_days: u64,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Which {
    ChequeBook,
    Cache,
    History,
    Queue,
}

/// `state dump`: the bytes for stdout.
pub fn dump_to(state: &config::State, which: Which, to: Format) -> Result<Vec<u8>> {
    to.available()?;
    if to == Format::Cbor && crate::output::stdout_is_terminal() {
        bail!("cbor is binary: redirect stdout to a file (`> state.cbor`)");
    }
    dump(state, which, to)
}

/// The state file `which`, as the client would load it, in the format `to`. Nothing is
/// written. A missing file is its empty state; an unreadable one is an error (even the
/// cache, which a session would drop).
fn dump(state: &config::State, which: Which, to: Format) -> Result<Vec<u8>> {
    match which {
        Which::ChequeBook => encode(
            to,
            &store::read(&state.cheque_book, ChequeBook::default, ChequeBook::apply)?,
        ),
        Which::Cache => encode(to, &read::<Cache>(&state.cache)?),
        Which::History => encode(to, &read::<History>(&state.history)?),
        Which::Queue => encode(to, &read::<Queued>(&state.queue)?),
    }
}

/// The snapshot at `path`, in its format, or the default if there is none.
fn read<T: Stored + Default>(path: &Path) -> Result<T> {
    let format = Format::of(path)?;
    match std::fs::read(path) {
        Ok(bytes) => {
            decode(format, &bytes).with_context(|| format!("{} is unreadable", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("konduit-state-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_extension_names_the_format() {
        assert_eq!(Format::of(Path::new("a/cache.cbor")).unwrap(), Format::Cbor);
        // Anything not json or toml is CBOR, as before.
        assert_eq!(Format::of(Path::new("cache")).unwrap(), Format::Cbor);
        assert_eq!(Format::of(Path::new("cache.bin")).unwrap(), Format::Cbor);
    }

    #[cfg(not(feature = "human"))]
    #[test]
    fn json_and_toml_are_refused_without_human() {
        for path in ["s/history.json", "s/cache.TOML"] {
            let e = format!("{:#}", Format::of(Path::new(path)).unwrap_err());
            assert!(e.contains(path), "{e}");
            assert!(e.contains("`human` feature"), "{e}");
        }
        // Not misread as CBOR either: the store refuses before touching the file.
        let path = dir("refuse").join("book.json");
        fs::write(&path, "{}").unwrap();
        let e = store::open(path, ChequeBook::default, ChequeBook::apply)
            .err()
            .unwrap();
        assert!(format!("{e:#}").contains("`human` feature"), "{e:#}");
        assert!(Format::Json.available().is_err());
        assert!(Format::Cbor.available().is_ok());
    }

    #[cfg(feature = "human")]
    mod human {
        use super::*;
        use cardano_sdk::Hash;
        use konduit_client::{
            book_keeper::{BookKeeper, Stub},
            history::{Event, StageKind},
        };
        use konduit_core::{Duration, Keytag, Lock};

        fn keytag(n: u8) -> Keytag {
            Keytag::try_from([vec![1u8; 32], vec![n]].concat()).unwrap()
        }

        fn history(amount: u64) -> History {
            let mut history = History::default();
            history.push(
                Duration::from_millis(7),
                Event::Observed {
                    keytag: keytag(1),
                    stage: StageKind::Opened,
                    amount,
                    txid: Hash::from([5; 32]),
                },
            );
            // Pending: a `Lock -> Keytag` map, keyed by a string in JSON and TOML.
            history.push(
                Duration::from_millis(8),
                Event::Committed {
                    keytag: keytag(1),
                    rail: "cln".into(),
                    lock: Lock([2; 32]),
                    index: 0,
                    amount: 10,
                    fee: 1,
                },
            );
            history
        }

        fn book() -> ChequeBook {
            let mut book = ChequeBook::default();
            for n in 1..3 {
                book.record(
                    Lock([n; 32]),
                    Stub {
                        keytag: keytag(n),
                        index: n as u64,
                        timeout: Duration::from_millis(1_800_000_000_000),
                    },
                );
            }
            book
        }

        fn cbor<T: Stored>(value: &T) -> Vec<u8> {
            minicbor::to_vec(value).unwrap()
        }

        fn queued() -> Queued {
            use konduit_client::{
                l1::Intent,
                queue::{InFlight, Open},
            };
            let open = Open {
                adaptor: "http://adaptor".into(),
                adaptor_key: konduit_core::SigningKey::from([2; 32]).verifying_key(),
                close_period_ms: 3_600_000,
                amount: 5_000_000,
            };
            Queued {
                steps: [(keytag(1), Intent::Close), (keytag(2), Intent::Add(7))].into(),
                opens: [(keytag(3), open.clone())].into(),
                in_flight: vec![InFlight {
                    txid: Hash::from([5; 32]),
                    steps: [(keytag(4), Intent::Elapse)].into(),
                    opens: [(keytag(5), open)].into(),
                }],
            }
        }

        #[test]
        fn the_queue_round_trips_in_each_format() {
            let q = queued();
            for format in [Format::Json, Format::Toml, Format::Cbor] {
                let back: Queued = decode(format, &encode(format, &q).unwrap())
                    .unwrap_or_else(|e| panic!("{format}: {e:#}"));
                assert_eq!(back, q, "{format}");
            }
        }

        #[test]
        fn each_format_round_trips() {
            let (h, b) = (history(10), book());
            for format in [Format::Json, Format::Toml, Format::Cbor] {
                let back: History = decode(format, &encode(format, &h).unwrap()).unwrap();
                assert_eq!(back, h, "{format}");
                let back: ChequeBook = decode(format, &encode(format, &b).unwrap()).unwrap();
                assert_eq!(cbor(&back), cbor(&b), "{format}");
                let back: Cache = decode(format, &encode(format, &Cache::default()).unwrap())
                    .unwrap_or_else(|e| panic!("{format}: {e:#}"));
                assert_eq!(cbor(&back), cbor(&Cache::default()), "{format}");
            }
            let text = String::from_utf8(encode(Format::Toml, &h).unwrap()).unwrap();
            assert!(text.contains("[pending]"), "{text}");
        }

        #[test]
        fn toml_refuses_an_integer_past_i64() {
            let big = history(i64::MAX as u64 + 1);
            let e = format!("{:#}", encode(Format::Toml, &big).unwrap_err());
            assert!(e.contains("entries[0].event"), "{e}");
            assert!(e.contains("amount"), "{e}");
            // At i64::MAX it is fine; and JSON and CBOR take any u64.
            encode(Format::Toml, &history(i64::MAX as u64)).unwrap();
            encode(Format::Json, &big).unwrap();
            encode(Format::Cbor, &big).unwrap();
        }

        /// The cheque book in each format, journal and all: what `open` appends, a fresh
        /// `open` folds into the snapshot in the snapshot's own format.
        #[test]
        fn the_cheque_book_keeps_its_format_and_its_journal() {
            let d = dir("book");
            for name in ["book.json", "book.toml", "book.cbor"] {
                let path = d.join(name);
                let format = Format::of(&path).unwrap();
                let (b, append) =
                    store::open(path.clone(), ChequeBook::default, ChequeBook::apply).unwrap();
                let mut keeper = BookKeeper::new(b);
                keeper.on_change(append);
                keeper
                    .record(
                        Lock([9; 32]),
                        Stub {
                            keytag: keytag(9),
                            index: 4,
                            timeout: Duration::from_millis(1_800_000_000_000),
                        },
                    )
                    .unwrap();
                drop(keeper);

                // Only journalled so far: `read` sees it, and writes nothing.
                let seen: ChequeBook =
                    store::read(&path, ChequeBook::default, ChequeBook::apply).unwrap();
                assert!(seen.get(&Lock([9; 32])).is_some(), "{name}");
                assert!(!path.exists(), "{name}");

                // A fresh open folds it in, in the path's format.
                let (b, _) =
                    store::open(path.clone(), ChequeBook::default, ChequeBook::apply).unwrap();
                let on_disk: ChequeBook = decode(format, &fs::read(&path).unwrap()).unwrap();
                assert_eq!(cbor(&on_disk), cbor(&b), "{name}");
                assert!(on_disk.get(&Lock([9; 32])).is_some(), "{name}");
            }
        }

        #[test]
        fn dump_reads_any_format_into_any() {
            let d = dir("dump");
            let h = history(10);
            for from in ["history.json", "history.toml", "history.cbor"] {
                let path = d.join(from);
                fs::write(&path, encode(Format::of(&path).unwrap(), &h).unwrap()).unwrap();
                let state = config::State {
                    history: path,
                    ..Default::default()
                };
                for to in [Format::Json, Format::Toml, Format::Cbor] {
                    let bytes = dump(&state, Which::History, to).unwrap();
                    assert_eq!(decode::<History>(to, &bytes).unwrap(), h, "{from} -> {to}");
                }
            }
            // A missing file dumps empty; a garbled one is an error, not an empty dump.
            let state = config::State {
                cache: d.join("none.json"),
                history: d.join("bad.json"),
                ..Default::default()
            };
            dump(&state, Which::Cache, Format::Json).unwrap();
            fs::write(&state.history, "{").unwrap();
            assert!(dump(&state, Which::History, Format::Json).is_err());
        }
    }
}
