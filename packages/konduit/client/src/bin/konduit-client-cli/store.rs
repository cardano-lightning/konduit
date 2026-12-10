//! Keeps state on disk, as a snapshot and a journal.
//!
//! Each invocation of the cli is a fresh process, so what it must remember
//! has to outlive it. Every change is *appended* to `<path>.journal` and synced
//! before whatever it guards goes ahead; the snapshot at `<path>` is only
//! rewritten when the store is opened, folding the journal into it.
//!
//! Generic over the state `S` and its changes `C`, so the same store keeps the
//! session state and the stubs.
//!
//! The snapshot is in the format its path's extension names ([`state::Format`]). The journal
//! is CBOR whatever the snapshot's format: it is internal and append-only, and folded into the
//! snapshot on the next open. So `stubs.json` sits beside a `stubs.json.journal`
//! of CBOR, and the JSON lags the journal until then; [`read`] replays it without writing.

use crate::state::{self, Stored};
use anyhow::{Context, anyhow};
use minicbor::{Decode, Encode};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

/// Records one change, durably.
pub type Append<C> = Box<dyn FnMut(&C) -> Result<(), io::Error>>;

/// Loads the state at `path` (or `init()` if there is none), replaying any
/// journal over it with `apply`. Returns it, and the function that records
/// each further change.
pub fn open<S, C>(
    path: PathBuf,
    init: impl FnOnce() -> S,
    apply: fn(&mut S, &C),
) -> Result<(S, Append<C>), anyhow::Error>
where
    S: Stored,
    C: Encode<()> + for<'b> Decode<'b, ()> + 'static,
{
    let format = state::Format::of(&path)?;
    ensure_parent(&path)?;
    let journal_path = journal_of(&path);
    let (state, changes) = load(&path, &journal_path, format, init, apply)?;

    // Fold the journal into the snapshot, then start it afresh. Snapshot first:
    // if we die between the two, replaying the old journal over the new
    // snapshot must change nothing (changes are idempotent).
    if !changes.is_empty() {
        write_atomic(&path, &state::encode(format, &state)?)?;
        fs::write(&journal_path, [])
            .with_context(|| format!("truncating {}", journal_path.display()))?;
    }

    let mut journal = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&journal_path)
        .with_context(|| format!("opening {}", journal_path.display()))?;
    let append = move |change: &C| -> Result<(), io::Error> {
        let bytes = minicbor::to_vec(change).map_err(|e| io::Error::other(e.to_string()))?;
        journal.write_all(&bytes)?;
        journal.sync_data()?;
        Ok(())
    };
    Ok((state, Box::new(append)))
}

/// The state at `path` with its journal replayed, as [`open`] would load it, but changing
/// nothing on disk.
pub fn read<S, C>(
    path: &Path,
    init: impl FnOnce() -> S,
    apply: fn(&mut S, &C),
) -> Result<S, anyhow::Error>
where
    S: Stored,
    C: for<'b> Decode<'b, ()>,
{
    let format = state::Format::of(path)?;
    Ok(load(path, &journal_of(path), format, init, apply)?.0)
}

/// `<path>.journal`.
fn journal_of(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(".journal");
    PathBuf::from(p)
}

/// The snapshot (or `init()`) with the journal's changes applied; and those changes.
fn load<S, C>(
    path: &Path,
    journal_path: &Path,
    format: state::Format,
    init: impl FnOnce() -> S,
    apply: fn(&mut S, &C),
) -> Result<(S, Vec<C>), anyhow::Error>
where
    S: Stored,
    C: for<'b> Decode<'b, ()>,
{
    let mut state = match fs::read(path) {
        Ok(bytes) => state::decode::<S>(format, &bytes)
            .with_context(|| format!("{} is unreadable", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => init(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let changes = read_journal::<C>(journal_path)?;
    for change in &changes {
        apply(&mut state, change);
    }
    Ok((state, changes))
}

/// A journal is a CBOR sequence: the changes, one after another.
fn read_journal<C>(path: &Path) -> Result<Vec<C>, anyhow::Error>
where
    C: for<'b> Decode<'b, ()>,
{
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut decoder = minicbor::Decoder::new(&bytes);
    let mut changes = Vec::new();
    while decoder.position() < bytes.len() {
        match decoder.decode::<C>() {
            Ok(change) => changes.push(change),
            // A crash can leave half an entry at the end. It was never
            // acknowledged, so whatever it guarded never went ahead.
            Err(e) if e.is_end_of_input() => {
                tracing::warn!(path = %path.display(), "store.torn_entry");
                break;
            }
            Err(e) => return Err(anyhow!("{} is unreadable: {e}", path.display())),
        }
    }
    Ok(changes)
}

/// Makes the directory `path` goes in, if it has one and it is missing.
pub fn ensure_parent(path: &Path) -> Result<(), anyhow::Error> {
    match path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        Some(dir) => fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display())),
        None => Ok(()),
    }
}

/// Write-then-rename, so a crash leaves the old file or the new, never half.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), anyhow::Error> {
    ensure_parent(path)?;
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Default, PartialEq, Encode, Decode, serde::Serialize, serde::Deserialize)]
    struct Total(#[n(0)] u64);

    #[derive(Debug, Encode, Decode)]
    struct Add(#[n(0)] u64);

    fn apply(total: &mut Total, add: &Add) {
        total.0 += add.0;
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("konduit-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn journal_replays_and_folds_into_the_snapshot() {
        let path = dir("fold").join("state");

        let (total, mut append) = open(path.clone(), Total::default, apply).unwrap();
        assert_eq!(total, Total(0));
        append(&Add(2)).unwrap();
        append(&Add(5)).unwrap();
        drop(append);

        // A fresh run sees both, and folds them into the snapshot...
        let (total, mut append) = open(path.clone(), Total::default, apply).unwrap();
        assert_eq!(total, Total(7));
        assert_eq!(
            fs::metadata(format!("{}.journal", path.display()))
                .unwrap()
                .len(),
            0,
            "the journal was folded into the snapshot"
        );
        append(&Add(1)).unwrap();
        drop(append);

        // ...and the next run sees the snapshot plus the new journal.
        let (total, _) = open(path, Total::default, apply).unwrap();
        assert_eq!(total, Total(8));
    }

    #[test]
    fn a_torn_tail_is_ignored_but_corruption_is_not() {
        let path = dir("torn").join("state");
        let journal = PathBuf::from(format!("{}.journal", path.display()));

        let (_, mut append) = open(path.clone(), Total::default, apply).unwrap();
        append(&Add(3)).unwrap();
        drop(append);

        // Half an entry at the end: ignored.
        let mut bytes = fs::read(&journal).unwrap();
        bytes.push(0x81); // an array of one... and then nothing
        fs::write(&journal, &bytes).unwrap();
        let (total, _) = open(path.clone(), Total::default, apply).unwrap();
        assert_eq!(total, Total(3));

        // Garbage in the middle is not a torn tail: refuse, don't guess.
        let mut bytes = fs::read(&journal).unwrap();
        bytes.splice(0..0, [0xff]);
        fs::write(&journal, &bytes).unwrap();
        assert!(open(path, Total::default, apply).is_err());
    }
}
