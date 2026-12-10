//! The state files (`[state]`), held for one command: locked, so a second command fails at once
//! instead of overwriting what this one saves; loaded; and saved at the end, also when the
//! command failed (a sync's cache must survive a later failure). Not after a panic: the save is
//! a call in `main`, not a `Drop`. The stubs are not saved at the end: each change is journaled
//! before it applies ([`store`]).

use crate::{config, errors::Error, state, store};
use anyhow::{Context, anyhow, bail};
use konduit_client::{cache::Cache, history::History, state::State, stubs::Save, stubs::Stubs};
use konduit_tx2::Saved;
use std::{
    fs::{File, OpenOptions, TryLockError},
    path::{Path, PathBuf},
};

pub struct Files {
    /// Held while this lives; the OS lets go when the process ends, however it ends.
    _lock: File,
    cache: Snapshot,
    history: Snapshot,
    queue: Snapshot,
}

impl Files {
    /// Takes the lock (`<stubs>.lock`), then loads the state, and where the stubs' changes go.
    pub fn open(paths: &config::State) -> anyhow::Result<(Self, State, Save)> {
        let lock = lock(&paths.stubs)?;
        let (cache, cache_file) = Snapshot::load::<Cache>(&paths.cache, true)?;
        let (history, history_file) = Snapshot::load::<History>(&paths.history, true)?;
        // The queue is the user's intent: one that won't decode is refused, not dropped.
        let (queue, queue_file) = Snapshot::load::<Saved>(&paths.queue, false)?;
        let (stubs, save) = store::open(paths.stubs.clone(), Stubs::default, Stubs::apply)?;
        let files = Self {
            _lock: lock,
            cache: cache_file,
            history: history_file,
            queue: queue_file,
        };
        let state = State {
            cache,
            history,
            queue,
            stubs,
        };
        Ok((files, state, save))
    }

    /// Saves what changed, whatever `out` the command came to, then hands `out` back. A failed
    /// save fails a command that didn't fail.
    pub fn save<T>(self, state: &State, out: Result<T, Error>) -> Result<T, Error> {
        let cache = self.cache.save(&state.cache);
        if let Err(e) = &cache {
            tracing::warn!(path = %self.cache.path.display(), error = %format_args!("{e:#}"), "store.cache_save_failed");
        }
        let history = self.history.save(&state.history);
        if let Err(e) = &history {
            tracing::warn!(path = %self.history.path.display(), error = %format_args!("{e:#}"), "store.history_save_failed");
        }
        let queue = self.queue.save(&state.queue);
        if let Err(e) = &queue {
            tracing::warn!(path = %self.queue.path.display(), error = %format_args!("{e:#}"), "store.queue_save_failed");
        }
        let out = out?;
        cache.map_err(Error::state)?;
        history.map_err(Error::state)?;
        queue.map_err(Error::state)?;
        Ok(out)
    }
}

/// The lock file beside the stubs, held: it fails at once if another command holds it.
fn lock(stubs: &Path) -> anyhow::Result<File> {
    let mut path = stubs.as_os_str().to_owned();
    path.push(".lock");
    let path = PathBuf::from(path);
    store::ensure_parent(&path)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => {
            bail!("another command is using the state ({})", path.display())
        }
        Err(TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("locking {}", path.display()))
        }
    }
}

/// A snapshot kept in a file: where, and what it held when loaded (so an unchanged one is not
/// rewritten).
struct Snapshot {
    path: PathBuf,
    format: state::Format,
    loaded: Vec<u8>,
}

impl Snapshot {
    /// Loads the snapshot at `path`, or `T::default()` if there is none. One that won't decode
    /// is dropped if `forgiving` (it only saves asking), else refused (it's the user's).
    fn load<T>(path: &Path, forgiving: bool) -> anyhow::Result<(T, Self)>
    where
        T: Default + state::Stored,
    {
        // A format this build lacks is refused, forgiving or not: never misread, never lost.
        let format = state::Format::of(path)?;
        let empty = || {
            let value = T::default();
            let loaded = state::encode(format, &value).unwrap_or_default();
            (value, loaded)
        };
        let (value, loaded) = match std::fs::read(path) {
            Ok(bytes) => match state::decode::<T>(format, &bytes) {
                Ok(value) => (value, bytes),
                Err(e) if forgiving => {
                    tracing::warn!(path = %path.display(), error = %format_args!("{e:#}"), "store.discarded");
                    empty()
                }
                Err(e) => return Err(anyhow!("{} is unreadable: {e:#}", path.display())),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => empty(),
            Err(e) if forgiving => {
                tracing::warn!(path = %path.display(), error = %e, "store.discarded");
                empty()
            }
            Err(e) => return Err(anyhow!("reading {}: {e}", path.display())),
        };
        Ok((
            value,
            Self {
                path: path.to_path_buf(),
                format,
                loaded,
            },
        ))
    }

    fn save<T: state::Stored>(&self, value: &T) -> anyhow::Result<()> {
        let bytes = state::encode(self.format, value)?;
        if bytes == self.loaded {
            return Ok(());
        }
        store::write_atomic(&self.path, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use konduit_client::{confirm::Error::Declined, history::Event};
    use konduit_core::Keytag;

    fn paths(name: &str) -> config::State {
        let d = std::env::temp_dir().join(format!("konduit-files-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        config::State {
            stubs: d.join("stubs.cbor"),
            cache: d.join("cache.cbor"),
            history: d.join("history.cbor"),
            queue: d.join("queue.cbor"),
        }
    }

    #[test]
    fn a_second_holder_fails_at_once() {
        let paths = paths("lock");
        let (files, _, _) = Files::open(&paths).unwrap();
        let Err(e) = Files::open(&paths) else {
            panic!("a second holder got the lock")
        };
        assert!(
            e.to_string().contains("another command is using the state"),
            "{e}"
        );
        drop(files);
        let _again = Files::open(&paths).unwrap();
    }

    #[test]
    fn the_state_is_saved_after_an_error() {
        let paths = paths("save-after-error");
        let (files, mut state, _) = Files::open(&paths).unwrap();
        let keytag = Keytag::new(
            &konduit_tx2::fixtures::vk(konduit_tx2::fixtures::CONSUMER),
            &konduit_core::Tag::from(b"t".to_vec()),
        );
        state.log(Event::Gone {
            keytag,
            txid: konduit_tx2::fixtures::input(1, 0).transaction_id(),
        });
        let out = files.save(&state, Err::<(), _>(Error::from(Declined("done"))));
        assert!(matches!(
            out,
            Err(Error::Lib(konduit_client::Error::Confirm(Declined(_))))
        ));
        let (_, state, _) = Files::open(&paths).unwrap();
        assert_eq!(state.history.len(), 1);
    }
}
