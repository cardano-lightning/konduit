//! A binary's config: TOML files layered in order, then env vars under the binary's own
//! prefix. Each layer wins over the ones before it, so env wins over every file.
//!
//! **Env.** `<PREFIX><KEY>`, with `__` between nested keys: under `KONDUIT_SERVER_`,
//! `KONDUIT_SERVER_ADMIN__EVERY=2s` sets `admin.every`. Values stay text (`0097` is not 97);
//! a field that wants a number or bool parses it. Inside a `backend = ...` enum serde can't,
//! so numbers there use [`num`]. Arrays and tables (`[a, b]`, `{k = v}`) are parsed.
//!
//! **Bytes** ([`bytes`]) are hex, or text after an `@`: `tag = "@consumer-gateway"`.
//!
//! **File references.** In any layer, at any depth, a key `<name>_file` holds a path; the
//! file's contents, trimmed, become `<name>`. A relative path is taken from the directory of
//! the TOML that sets it, or from the working directory when set by env. Secrets stay out of
//! configs this way:
//!
//! ```toml
//! signing_key_file = "secrets/adaptor.key"   # beside this TOML, 0600
//! ```
//!
//! One layer may set `<name>` or `<name>_file`, not both. Between layers the later wins,
//! whichever form it takes.

use std::path::{Path, PathBuf};

use figment::providers::{Env, Format, Toml};
use figment::value::{Dict, Map, Value};
use figment::{Figment, Metadata, Profile, Provider};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// The suffix marking a key whose value is a path to read the real value from.
pub const FILE_SUFFIX: &str = "_file";

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct Error(Box<figment::Error>);

impl From<figment::Error> for Error {
    fn from(e: figment::Error) -> Self {
        Self(Box::new(e))
    }
}

/// Where one binary's config comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sources {
    /// Merged in order, each over the ones before. A missing file is an empty layer.
    pub files: Vec<PathBuf>,
    /// The binary's own, e.g. `KONDUIT_SERVER_`. Merged last.
    pub env_prefix: String,
}

impl Sources {
    pub fn new(files: impl IntoIterator<Item = impl Into<PathBuf>>, env_prefix: &str) -> Self {
        Self {
            files: files.into_iter().map(Into::into).collect(),
            env_prefix: env_prefix.to_string(),
        }
    }

    /// Not yet extracted, for callers that merge more providers.
    pub fn figment(&self) -> Figment {
        files(&self.files).merge(Refs(EnvText(Env::prefixed(&self.env_prefix).split("__"))))
    }

    pub fn load<T: DeserializeOwned>(&self) -> Result<T, Error> {
        Ok(self.figment().extract_lossy()?)
    }
}

/// The file layers alone, without env: for checking files as they stand. A missing file is
/// an empty layer, and a relative path is taken from the working directory only (never
/// searched for in its parents, as `Toml::file` would).
pub fn files<P: AsRef<Path>>(files: &[P]) -> Figment {
    files
        .iter()
        .map(AsRef::as_ref)
        .filter(|path| path.exists())
        .fold(Figment::new(), |figment, path| {
            figment.merge(Refs(Toml::file_exact(path)))
        })
}

/// Env with its values kept as text: figment's own `Env` reads `0097` as the number 97.
/// Arrays and tables are still parsed.
struct EnvText(Env);

impl Provider for EnvText {
    fn metadata(&self) -> Metadata {
        self.0.metadata()
    }

    fn data(&self) -> figment::Result<Map<Profile, Dict>> {
        let mut root = Dict::new();
        for (key, text) in self.0.iter() {
            let value = match text.parse::<Value>() {
                Ok(value @ (Value::Array(..) | Value::Dict(..))) => value,
                _ => Value::from(text),
            };
            let mut parts: Vec<&str> = key.as_str().split('.').collect();
            let last = parts.pop().unwrap_or_default();
            let mut dict = &mut root;
            for part in parts {
                let entry = dict
                    .entry(part.to_string())
                    .or_insert_with(|| Value::from(Dict::new()));
                if entry.as_dict().is_none() {
                    *entry = Value::from(Dict::new());
                }
                let Value::Dict(_, inner) = entry else {
                    unreachable!("just made a dict")
                };
                dict = inner;
            }
            dict.insert(last.to_string(), value);
        }
        Ok(Map::from([(Profile::Default, root)]))
    }
}

/// One layer, its `<name>_file` keys replaced by `<name>` = the file's contents. Keeps the
/// inner provider's metadata, so errors still name the layer.
struct Refs<P>(P);

impl<P: Provider> Provider for Refs<P> {
    fn metadata(&self) -> Metadata {
        self.0.metadata()
    }

    fn data(&self) -> figment::Result<Map<Profile, Dict>> {
        let metadata = self.0.metadata();
        let base = metadata
            .source
            .as_ref()
            .and_then(|source| source.file_path())
            .and_then(Path::parent);
        self.0
            .data()?
            .into_iter()
            .map(|(profile, dict)| Ok((profile, resolve(dict, base, "")?)))
            .collect::<Result<_, String>>()
            .map_err(figment::Error::from)
    }

    fn profile(&self) -> Option<Profile> {
        self.0.profile()
    }
}

/// `dict` with each `<name>_file` read into `<name>`; `at` is the dotted path to `dict`.
fn resolve(dict: Dict, base: Option<&Path>, at: &str) -> Result<Dict, String> {
    let (refs, plain): (Vec<_>, Vec<_>) = dict
        .into_iter()
        .partition(|(key, _)| ref_name(key).is_some());
    let mut out = Dict::new();
    for (key, value) in plain {
        let value = match value {
            Value::Dict(tag, inner) => {
                Value::Dict(tag, resolve(inner, base, &format!("{at}{key}."))?)
            }
            value => value,
        };
        out.insert(key, value);
    }
    for (key, value) in refs {
        let name = ref_name(&key).unwrap_or_default().to_string();
        if out.contains_key(&name) {
            return Err(format!(
                "`{at}{name}` and `{at}{key}` are both set: set one"
            ));
        }
        let path = value
            .as_str()
            .map(|path| locate(Path::new(path), base))
            .ok_or_else(|| format!("`{at}{key}`: not a path"))?;
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("`{at}{key}`: reading {}: {e}", path.display()))?;
        out.insert(name, Value::from(text.trim().to_string()));
    }
    Ok(out)
}

/// `<name>` if `key` is `<name>_file`, `<name>` not empty.
fn ref_name(key: &str) -> Option<&str> {
    key.strip_suffix(FILE_SUFFIX)
        .filter(|name| !name.is_empty())
}

fn locate(path: &Path, base: Option<&Path>) -> PathBuf {
    match base {
        Some(base) if path.is_relative() => base.join(path),
        _ => path.to_path_buf(),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    #[error(transparent)]
    Toml(#[from] toml::ser::Error),
    #[error("`{0}`: not a table")]
    NotATable(String),
}

/// `value` as TOML, each secret `(dotted key, path)` written as `<key>_file = "<path>"` in
/// place of its value, which is dropped (a file may not set both).
pub fn template<T: Serialize>(
    value: &T,
    secrets: &[(&str, &str)],
) -> Result<String, TemplateError> {
    let mut root = toml::Table::try_from(value)?;
    for (key, path) in secrets {
        let (parents, last) = match key.rsplit_once('.') {
            Some((parents, last)) => (parents.split('.').collect(), last),
            None => (vec![], *key),
        };
        let mut table = &mut root;
        for (i, part) in parents.iter().enumerate() {
            table = table
                .entry(*part)
                .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                .as_table_mut()
                .ok_or_else(|| TemplateError::NotATable(parents[..=i].join(".")))?;
        }
        table.remove(last);
        table.insert(format!("{last}{FILE_SUFFIX}"), toml::Value::from(*path));
    }
    Ok(toml::to_string_pretty(&root)?)
}

/// A number, or text that parses as one: what env gives. For numbers inside a
/// `backend = ...` (internally tagged) enum, where figment's own leniency can't reach.
pub mod num {
    use serde::{Deserialize, Deserializer, de::Error};
    use std::{fmt::Display, str::FromStr};

    pub fn deserialize<'de, D, T>(d: D) -> Result<T, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de> + FromStr,
        T::Err: Display,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw<T> {
            Num(T),
            Text(String),
        }
        match Raw::<T>::deserialize(d)? {
            Raw::Num(n) => Ok(n),
            Raw::Text(text) => text
                .trim()
                .parse()
                .map_err(|e| D::Error::custom(format!("`{text}`: {e}"))),
        }
    }
}

/// Bytes: hex, or, after a leading `@`, the rest as UTF-8 text (`@consumer-gateway`).
pub mod bytes {
    use serde::{Deserialize, Deserializer, de::Error};

    pub fn parse(text: &str) -> Result<Vec<u8>, String> {
        match text.strip_prefix('@') {
            Some(rest) => Ok(rest.as_bytes().to_vec()),
            None => hex::decode(text).map_err(|e| format!("`{text}`: not hex ({e}); `@` for text")),
        }
    }

    /// Into any `T: From<Vec<u8>>`, e.g. `#[serde(deserialize_with = "bytes::deserialize")]`.
    pub fn deserialize<'de, D, T>(d: D) -> Result<T, D::Error>
    where
        D: Deserializer<'de>,
        T: From<Vec<u8>>,
    {
        let text = String::deserialize(d)?;
        parse(&text).map(T::from).map_err(D::Error::custom)
    }
}

/// `std::time::Duration` as a humantime string (`30s`, `1h 30m`). Reads a bare integer as
/// seconds, which is what env gives for `30`.
pub mod duration {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    use std::time::Duration;

    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&humantime::format_duration(*d).to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Secs(u64),
            Text(String),
        }
        match Raw::deserialize(d)? {
            Raw::Secs(secs) => Ok(Duration::from_secs(secs)),
            Raw::Text(text) => match text.trim().parse() {
                Ok(secs) => Ok(Duration::from_secs(secs)),
                Err(_) => humantime::parse_duration(&text)
                    .map_err(|e| D::Error::custom(format!("`{text}`: {e}"))),
            },
        }
    }
}

/// Secret key files: 32 bytes as lowercase hex and a newline, `0600`, in a `0700` dir.
#[cfg(feature = "keygen")]
pub mod key {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::Path;

    #[derive(Debug, thiserror::Error)]
    pub enum Error {
        #[error("{0}: {1}")]
        Io(String, std::io::Error),
        #[error("{0}: not 32 bytes of hex")]
        NotAKey(String),
    }

    fn io(path: &Path) -> impl Fn(std::io::Error) -> Error + '_ {
        move |e| Error::Io(path.display().to_string(), e)
    }

    /// Whether [`ensure`] found the key or wrote it.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Outcome {
        Kept,
        Wrote,
    }

    /// The key at `path`, first written as fresh random bytes if there is none.
    pub fn ensure(path: &Path) -> Result<([u8; 32], Outcome), Error> {
        if path.exists() {
            return Ok((read(path)?, Outcome::Kept));
        }
        let key = generate();
        write(path, &key)?;
        Ok((key, Outcome::Wrote))
    }

    pub fn generate() -> [u8; 32] {
        let mut key = [0; 32];
        rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut key);
        key
    }

    /// Writes `key` to `path`, which must not exist.
    pub fn write(path: &Path, key: &[u8; 32]) -> Result<(), Error> {
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(io(dir))?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .map_err(io(dir))?;
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(io(path))?;
        writeln!(file, "{}", hex::encode(key)).map_err(io(path))
    }

    pub fn parse(text: &str) -> Option<[u8; 32]> {
        let mut key = [0; 32];
        hex::decode_to_slice(text.trim(), &mut key).ok()?;
        Some(key)
    }

    pub fn read(path: &Path) -> Result<[u8; 32], Error> {
        let text = std::fs::read_to_string(path).map_err(io(path))?;
        parse(&text).ok_or_else(|| Error::NotAKey(path.display().to_string()))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn ensure_writes_once_then_keeps() {
            let dir =
                std::env::temp_dir().join(format!("konduit-config-key-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let path = dir.join("secrets/a.key");
            let (key, outcome) = ensure(&path).unwrap();
            assert_eq!(outcome, Outcome::Wrote);
            assert_eq!(ensure(&path).unwrap(), (key, Outcome::Kept));
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            assert!(write(&path, &[0; 32]).is_err(), "never overwrites");
        }
    }
}

#[cfg(feature = "clap")]
mod args {
    use std::path::{Path, PathBuf};

    use super::Sources;

    /// `--config`, for a binary that reads its config with [`Sources`].
    #[derive(Debug, Clone, clap::Args)]
    pub struct Args {
        /// TOML config. Repeat to layer several, each over the ones before
        #[arg(long, global = true)]
        pub config: Vec<PathBuf>,
    }

    impl Args {
        /// `default_file` stands in when no `--config` is given (and is an empty layer if
        /// missing). `env_prefix` is the binary's own.
        pub fn sources(&self, default_file: &Path, env_prefix: &str) -> Sources {
            match self.config.as_slice() {
                [] => Sources::new([default_file], env_prefix),
                files => Sources::new(files, env_prefix),
            }
        }
    }
}

#[cfg(feature = "clap")]
pub use args::Args;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Serialize};

    use super::*;

    /// Set by nothing, so the env layer is empty.
    const NO_ENV: &str = "KONDUIT_CONFIG_TEST_UNSET_";

    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct Cfg {
        key: String,
        #[serde(default)]
        keys: BTreeMap<String, String>,
        #[serde(default, with = "duration")]
        every: std::time::Duration,
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("konduit-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("secrets")).unwrap();
        d
    }

    fn put(path: PathBuf, text: &str) -> PathBuf {
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn file_refs_are_relative_to_their_toml_at_any_depth() {
        let d = dir("relative");
        put(d.join("secrets/a.key"), " aa\n");
        put(d.join("secrets/b.key"), "bb\n");
        let base = put(
            d.join("base.toml"),
            "key_file = \"secrets/a.key\"\n[keys]\nb_file = \"secrets/b.key\"\n",
        );
        let cfg: Cfg = Sources::new([base], NO_ENV).load().unwrap();
        assert_eq!(cfg.key, "aa");
        assert_eq!(cfg.keys, BTreeMap::from([("b".into(), "bb".into())]));
    }

    #[test]
    fn the_later_layer_wins_in_either_form() {
        let d = dir("layers");
        put(d.join("secrets/a.key"), "from-file");
        let literal = put(d.join("literal.toml"), "key = \"literal\"\n");
        let by_ref = put(d.join("ref.toml"), "key_file = \"secrets/a.key\"\n");
        let load = |files: [&PathBuf; 2]| Sources::new(files, NO_ENV).load::<Cfg>().unwrap().key;
        assert_eq!(load([&literal, &by_ref]), "from-file");
        assert_eq!(load([&by_ref, &literal]), "literal");
    }

    #[test]
    fn both_forms_in_one_layer_is_an_error() {
        let d = dir("both");
        put(d.join("secrets/a.key"), "x");
        let base = put(
            d.join("base.toml"),
            "key = \"y\"\nkey_file = \"secrets/a.key\"\n",
        );
        let err = Sources::new([base], NO_ENV)
            .load::<Cfg>()
            .unwrap_err()
            .to_string();
        assert!(err.contains("both set"), "{err}");
    }

    #[test]
    fn a_missing_ref_names_key_and_path() {
        let d = dir("missing-ref");
        let base = put(d.join("base.toml"), "key_file = \"secrets/nope.key\"\n");
        let err = Sources::new([base], NO_ENV)
            .load::<Cfg>()
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("key_file") && err.contains("nope.key"),
            "{err}"
        );
    }

    #[test]
    fn a_missing_file_is_an_empty_layer() {
        let d = dir("missing-layer");
        let base = put(d.join("base.toml"), "key = \"base\"\n");
        let cfg: Cfg = Sources::new([base, d.join("absent.toml")], NO_ENV)
            .load()
            .unwrap();
        assert_eq!(cfg.key, "base");
    }

    #[test]
    fn env_wins_and_nests_on_double_underscore() {
        // A prefix only this test sets.
        const PREFIX: &str = "KONDUIT_CONFIG_TEST_ENV_";
        let d = dir("env");
        put(d.join("b.key"), "from-env-ref");
        let base = put(d.join("base.toml"), "key = \"file\"\nevery = \"1m\"\n");
        // SAFETY: no other test reads or writes this prefix.
        unsafe {
            std::env::set_var(format!("{PREFIX}KEY"), "env");
            std::env::set_var(format!("{PREFIX}EVERY"), "30");
            std::env::set_var(format!("{PREFIX}KEYS__B_FILE"), d.join("b.key"));
        }
        let cfg: Cfg = Sources::new([base], PREFIX).load().unwrap();
        assert_eq!(cfg.key, "env");
        assert_eq!(cfg.every, std::time::Duration::from_secs(30));
        assert_eq!(cfg.keys["b"], "from-env-ref");
    }

    #[test]
    fn a_template_writes_secrets_as_refs_that_load() {
        let d = dir("template");
        put(d.join("secrets/a.key"), "aa");
        put(d.join("secrets/b.key"), "bb");
        let cfg = Cfg {
            key: "00".into(),
            keys: BTreeMap::new(),
            every: std::time::Duration::from_secs(90),
        };
        let text = template(
            &cfg,
            &[("key", "secrets/a.key"), ("keys.b", "secrets/b.key")],
        )
        .unwrap();
        assert!(!text.contains("\"00\""), "{text}");
        assert!(text.contains("1m 30s"), "{text}");
        let base = put(d.join("base.toml"), &text);
        let back: Cfg = Sources::new([base], NO_ENV).load().unwrap();
        assert_eq!(back.key, "aa");
        assert_eq!(back.keys["b"], "bb");
        assert_eq!(back.every, cfg.every);
    }

    #[test]
    fn env_values_stay_text_and_parse_where_wanted() {
        // A prefix only this test sets.
        const PREFIX: &str = "KONDUIT_CONFIG_TEST_TEXT_";
        #[derive(Debug, Deserialize)]
        #[serde(tag = "backend", rename_all = "kebab-case")]
        enum Backend {
            Node {
                #[serde(deserialize_with = "num::deserialize")]
                magic: u64,
            },
        }
        #[derive(Debug, Deserialize)]
        struct Cfg {
            #[serde(deserialize_with = "bytes::deserialize")]
            tag: Vec<u8>,
            #[serde(deserialize_with = "bytes::deserialize")]
            name: Vec<u8>,
            port: u16,
            on: bool,
            backend: Backend,
        }
        // SAFETY: no other test reads or writes this prefix.
        unsafe {
            std::env::set_var(format!("{PREFIX}TAG"), "0097");
            std::env::set_var(format!("{PREFIX}NAME"), "@ab");
            std::env::set_var(format!("{PREFIX}PORT"), "5663");
            std::env::set_var(format!("{PREFIX}ON"), "true");
            std::env::set_var(format!("{PREFIX}BACKEND__BACKEND"), "node");
            std::env::set_var(format!("{PREFIX}BACKEND__MAGIC"), "42");
        }
        let cfg: Cfg = Sources::new(Vec::<PathBuf>::new(), PREFIX).load().unwrap();
        assert_eq!(cfg.tag, vec![0x00, 0x97]);
        assert_eq!(cfg.name, b"ab".to_vec());
        assert_eq!((cfg.port, cfg.on), (5663, true));
        let Backend::Node { magic } = cfg.backend;
        assert_eq!(magic, 42);
    }

    #[test]
    fn bytes_are_hex_unless_at() {
        assert_eq!(bytes::parse("6161").unwrap(), b"aa".to_vec());
        assert_eq!(bytes::parse("@6161").unwrap(), b"6161".to_vec());
        assert_eq!(bytes::parse("@").unwrap(), Vec::<u8>::new());
        assert!(bytes::parse("consumer").is_err());
    }
}
