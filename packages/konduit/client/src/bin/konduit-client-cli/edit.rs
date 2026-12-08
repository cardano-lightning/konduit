//! The only writes to the config file, each asked for by a command: `init` writes a skeleton,
//! `adaptor add|del` edit `[adaptors]`. Edits go through `toml_edit`, so the user's comments
//! and layout stay as they were.

use anyhow::{Context, Result, anyhow, bail};
use konduit_client::config::Config as AdaptorUrls;
use std::path::Path;
use toml_edit::{DocumentMut, Item, Table, value};

/// What `init` writes: every section, commented, loadable once the secrets exist.
pub const SKELETON: &str = r#"# konduit-client-cli config. Env overrides any setting: KONDUIT_CLIENT_<KEY>, `__` between
# nested keys (KONDUIT_CLIENT_ADAPTORS__GATEWAY__URL). `<name>_file` reads a secret from a
# file, relative to this one.

# Pays for L1 txs (fuel, collateral, change). Required, even if it is one of the keys below.
wallet_key_file = "secrets/wallet.sk"     # or `wallet_key = "<hex>"`

# Signing keys, by name: they own the channels.
[keys]
# alice_file = "secrets/alice.sk"         # or `alice = "<hex>"`

# Konduit servers, by name. Edit with `konduit-client-cli adaptor add|del`.
[adaptors]
# [adaptors.gateway]
# url = "http://127.0.0.1:5663"

# The chain backend, for the `l1` commands.
# [cardano]
# backend = "kupo-node"                   # or "node", or "blockfrost" with `project_id`
# kupo_uri = "http://127.0.0.1:1443"
# socket = "node.socket"
# network_magic = 42

# State files, relative to the working directory.
[state]
cheque_book = ".konduit/cheque-book.cbor" # unrecoverable: back it up
cache = ".konduit/cache.cbor"             # recoverable: delete any time
history = ".konduit/history.cbor"         # unrecoverable, not critical
queue = ".konduit/queue.cbor"             # what `l1 submit` sends: your intent

# When a payment goes ahead without asking (`-y`: always).
[policy]
# max_fee = 5000                          # lovelace: a quote with a fee up to this is paid
# squash = "auto"                         # or "manual" (default): squash first unasked
"#;

/// Writes [`SKELETON`] to `path`, which must not exist.
pub fn init(path: &Path) -> Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => {
                anyhow!("{} exists: not overwriting it", path.display())
            }
            _ => anyhow!("creating {}: {e}", path.display()),
        })?;
    file.write_all(SKELETON.as_bytes())
        .with_context(|| format!("writing {}", path.display()))
}

/// `text` with `[adaptors.<name>] url = <url>` added. The name must be new.
pub fn add_adaptor(text: &str, name: &str, url: &str) -> Result<String> {
    let url = AdaptorUrls::normalize(url);
    if name.is_empty() {
        bail!("an adaptor needs a name");
    }
    if url.is_empty() {
        bail!("an adaptor needs a url");
    }
    let mut doc: DocumentMut = text.parse().context("the config is not valid TOML")?;
    let adaptors = adaptors_table(&mut doc)?;
    if adaptors.contains_key(name) {
        bail!("adaptor `{name}` is already set: `adaptor del {name}` first");
    }
    let mut table = Table::new();
    table.insert("url", value(url));
    adaptors.insert(name, Item::Table(table));
    Ok(doc.to_string())
}

/// `text` without `[adaptors.<name>]`, which must be there.
pub fn del_adaptor(text: &str, name: &str) -> Result<String> {
    let mut doc: DocumentMut = text.parse().context("the config is not valid TOML")?;
    let removed = match doc.get_mut("adaptors") {
        Some(item) => item
            .as_table_like_mut()
            .ok_or_else(|| anyhow!("`adaptors` is not a table"))?
            .remove(name),
        None => None,
    };
    if removed.is_none() {
        bail!("no adaptor `{name}` in the config");
    }
    Ok(doc.to_string())
}

/// `[adaptors]`, made (implicit, so no bare header is written) if missing.
fn adaptors_table(doc: &mut DocumentMut) -> Result<&mut Table> {
    let item = doc.entry("adaptors").or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    });
    item.as_table_mut()
        .ok_or_else(|| anyhow!("`adaptors` is not a table (an inline table can't be edited here)"))
}

/// Applies `edit` to the config at `path`, which must exist, and writes it back atomically.
pub fn edit_file(path: &Path, edit: impl FnOnce(&str) -> Result<String>) -> Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("no config at {}: run `init` first", path.display())
        }
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let edited = edit(&text)?;
    crate::store::write_atomic(path, edited.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = "# my wallet\nwallet_key = \"00\" # inline note\n\n[adaptors.gateway] # the gateway\nurl = \"http://g\"\n\n# chain\n[cardano]\nbackend = \"node\"\n";

    #[test]
    fn add_then_del_keeps_comments_and_layout() {
        let added = add_adaptor(START, "merchant", "http://m/").unwrap();
        for kept in ["# my wallet", "# inline note", "# the gateway", "# chain"] {
            assert!(added.contains(kept), "lost {kept:?}:\n{added}");
        }
        let doc: DocumentMut = added.parse().unwrap();
        assert_eq!(
            doc["adaptors"]["merchant"]["url"].as_str(),
            Some("http://m")
        );
        assert_eq!(doc["adaptors"]["gateway"]["url"].as_str(), Some("http://g"));

        let back = del_adaptor(&added, "merchant").unwrap();
        assert_eq!(back, START, "del undoes add exactly");

        let gone = del_adaptor(START, "gateway").unwrap();
        assert!(
            gone.contains("# my wallet") && gone.contains("# chain"),
            "{gone}"
        );
        assert!(!gone.contains("http://g"), "{gone}");
    }

    #[test]
    fn add_into_a_file_without_adaptors_writes_no_bare_header() {
        let added = add_adaptor("wallet_key = \"00\"\n", "g", "http://g").unwrap();
        assert!(!added.contains("[adaptors]\n"), "{added}");
        assert!(added.contains("[adaptors.g]"), "{added}");
    }

    #[test]
    fn add_refuses_a_name_in_use_and_del_an_unknown_one() {
        assert!(add_adaptor(START, "gateway", "http://x").is_err());
        assert!(del_adaptor(START, "nope").is_err());
        assert!(add_adaptor(START, "x", "  ").is_err());
    }

    #[test]
    fn the_skeleton_is_toml_and_takes_an_adaptor() {
        let added = add_adaptor(SKELETON, "gateway", "http://127.0.0.1:5663").unwrap();
        assert!(added.contains("# Signing keys, by name"), "{added}");
        let doc: DocumentMut = added.parse().unwrap();
        assert_eq!(
            doc["adaptors"]["gateway"]["url"].as_str(),
            Some("http://127.0.0.1:5663")
        );
    }

    #[test]
    fn init_refuses_to_overwrite() {
        let dir = std::env::temp_dir().join(format!("client-init-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("konduit-client.toml");
        init(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SKELETON);
        std::fs::write(&path, "mine").unwrap();
        assert!(init(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
    }
}
