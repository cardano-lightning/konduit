//! What a binary says of its own build: `<crate version> (<git describe>)`.
//!
//! A binary's `build.rs` calls [`emit`], which sets `GIT_HASH` for the crate; its clap
//! `version` is then [`version!`], and its version flag [`version_arg`] (feature `clap`) for
//! `-v` beside clap's `-V`. A server says the same at `/health`, wasm from `version()`.
//! Without a git checkout (a nix build, a tarball), set
//! `GIT_HASH` in the build's env; failing both, it reads `unknown`.

use std::process::Command;

/// `GIT_HASH` from the env if set, else `git describe --always --dirty`, else `unknown`.
pub fn git_hash() -> String {
    if let Some(hash) = std::env::var("GIT_HASH").ok().filter(|h| !h.is_empty()) {
        return hash;
    }
    git(&["describe", "--always", "--dirty=-dirty"]).unwrap_or_else(|| "unknown".to_string())
}

/// For a `build.rs`: sets `GIT_HASH` for the crate, and reruns when the checked out commit
/// moves or `GIT_HASH` changes.
pub fn emit() {
    println!("cargo:rerun-if-env-changed=GIT_HASH");
    if let Some(dir) = git(&["rev-parse", "--absolute-git-dir"]) {
        println!("cargo:rerun-if-changed={dir}/HEAD");
        println!("cargo:rerun-if-changed={dir}/index");
    }
    println!("cargo:rustc-env=GIT_HASH={}", git_hash());
}

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// `<version> (<git hash>)`, e.g. `0.0.0 (c7689db-dirty)`. Expands in the calling crate, so
/// its `build.rs` must call [`emit`].
#[macro_export]
macro_rules! version {
    () => {
        concat!(env!("CARGO_PKG_VERSION"), " (", env!("GIT_HASH"), ")")
    };
}

/// The version flag: `--version`, `-v` and `-V` (clap's own gives `-V` only). Use in place of
/// clap's: `#[command(version = version!(), disable_version_flag = true, arg = version_arg())]`.
#[cfg(feature = "clap")]
pub fn version_arg() -> clap::Arg {
    clap::Arg::new("version")
        .long("version")
        .short('v')
        .short_alias('V')
        .action(clap::ArgAction::Version)
        .help("Print version")
}
