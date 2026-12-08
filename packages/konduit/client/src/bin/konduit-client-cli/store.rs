//! Keeps state on disk, as a snapshot and a journal.
//!
//! Each invocation of the cli is a fresh process, so what it must remember
//! has to outlive it. Every change is *appended* to `<path>.journal` and synced
//! before whatever it guards goes ahead; the snapshot at `<path>` is only
//! rewritten when the store is opened, folding the journal into it.
//!
//! Generic over the state `S` and its changes `C`, so the same store keeps the
//! session state and the cheque book.

use anyhow::{Context, Result, anyhow};
use minicbor::{Decode, Encode};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

/// Loads the state at `path` (or `init()` if there is none), replaying any
/// journal over it with `apply`. Returns it, and the function that records
/// each further change.
pub fn open<S, C>(
    path: PathBuf,
    init: impl FnOnce() -> S,
    apply: fn(&mut S, &C),
) -> Result<(S, impl FnMut(&C) -> Result<()> + 'static)>
where
    S: Encode<()> + for<'b> Decode<'b, ()>,
    C: Encode<()> + for<'b> Decode<'b, ()>,
{
    ensure_parent(&path)?;
    let journal_path = {
        let mut p = path.clone().into_os_string();
        p.push(".journal");
        PathBuf::from(p)
    };

    let mut state = match fs::read(&path) {
        Ok(bytes) => minicbor::decode::<S>(&bytes)
            .map_err(|e| anyhow!("{} is unreadable: {e}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => init(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };

    let changes = read_journal::<C>(&journal_path)?;
    for change in &changes {
        apply(&mut state, change);
    }

    // Fold the journal into the snapshot, then start it afresh. Snapshot first:
    // if we die between the two, replaying the old journal over the new
    // snapshot must change nothing (changes are idempotent).
    if !changes.is_empty() {
        write_atomic(
            &path,
            &minicbor::to_vec(&state).map_err(|e| anyhow!("{e}"))?,
        )?;
        fs::write(&journal_path, [])
            .with_context(|| format!("truncating {}", journal_path.display()))?;
    }

    let mut journal = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&journal_path)
        .with_context(|| format!("opening {}", journal_path.display()))?;
    let append = move |change: &C| -> Result<()> {
        let bytes = minicbor::to_vec(change).map_err(|e| anyhow!("{e}"))?;
        journal.write_all(&bytes)?;
        journal.sync_data()?;
        Ok(())
    };
    Ok((state, append))
}

/// A journal is a CBOR sequence: the changes, one after another.
fn read_journal<C>(path: &Path) -> Result<Vec<C>>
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
fn ensure_parent(path: &Path) -> Result<()> {
    match path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        Some(dir) => fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display())),
        None => Ok(()),
    }
}

/// Write-then-rename, so a crash leaves the old file or the new, never half.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    ensure_parent(path)?;
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Default, PartialEq, Encode, Decode)]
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
