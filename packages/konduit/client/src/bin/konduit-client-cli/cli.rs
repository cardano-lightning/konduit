use crate::prompt;
use anyhow::{anyhow, bail};
use cardano_connector::CardanoConnector;
use cardano_sdk::{
    Address, Credential, Hash, Input, Network, NetworkId, Output, ProtocolParameters, SigningKey,
    Transaction, address::kind::Shelley, transaction::state::ReadyForSigning,
};
use cardano_wallet::Embedded;
use clap::Parser;
use http_client::{codec, transport};
use konduit_client::{
    book_keeper::{BookKeeper, ChequeBook},
    cache::{Cache, Resolution},
    config::Config as AdaptorConfig,
    history::{Entry, History},
    keyring::Keyring,
    session::Session,
};
#[cfg(feature = "bln")]
use konduit_core::Lock;
use konduit_core::{Duration, Keytag, Tag};
use konduit_l2_dto::squash;
use konduit_rail::RESERVED_NAME;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, Write},
    path::PathBuf,
    sync::Arc,
};

use crate::{
    config::{self, Config},
    edit, errors,
    output::{self, Format, Report},
    select, state, status, store,
};

type Reqwest = transport::Reqwest;

#[derive(Debug, Parser)]
#[command(
    name = "konduit-client-cli",
    about = "Konduit Consumer CLI",
    version = konduit_build_info::version!(),
    disable_version_flag = true,
    arg = konduit_build_info::version_arg(),
)]
pub struct Cli {
    #[command(subcommand)]
    pub cmd: Cmd,

    #[command(flatten)]
    pub config: konduit_config::Args,

    /// Skip confirmation prompts
    #[arg(short, long, global = true)]
    pub yes: bool,

    /// How the result is written to stdout.
    #[arg(long, value_enum, default_value_t = Format::Json, global = true)]
    pub fmt: Format,
}

impl Cli {
    /// Runs the command. The config-writing ones run on the file alone (it may not exist yet,
    /// or not be complete); the rest run under the loaded config.
    pub async fn run(self) -> anyhow::Result<Report> {
        match &self.cmd {
            Cmd::Init => {
                let path = self.config_file()?;
                edit::init(&path)?;
                eprintln!(
                    "wrote {}: set the wallet key and a signing key, then `adaptor add <name> <url>`",
                    path.display()
                );
                Ok(Report::Doc(json!({ "wrote": path })))
            }
            Cmd::Adaptor(args) => self.run_adaptor(args).map(Report::Doc),
            _ => self.load()?.run().await,
        }
    }

    fn sources(&self) -> konduit_config::Sources {
        self.config.sources(
            std::path::Path::new(config::DEFAULT_FILE),
            config::ENV_PREFIX,
        )
    }

    /// The one file an edit writes: the `--config` given, else the default.
    fn config_file(&self) -> anyhow::Result<PathBuf> {
        match self.config.config.as_slice() {
            [] => Ok(PathBuf::from(config::DEFAULT_FILE)),
            [one] => Ok(one.clone()),
            _ => bail!("this command writes one config file: give `--config` once"),
        }
    }

    fn run_adaptor(&self, args: &AdaptorArgs) -> anyhow::Result<Value> {
        Ok(match &args.cmd {
            AdaptorCmd::List => {
                let sources = self.sources();
                let only: config::AdaptorsOnly =
                    anyhow::Context::with_context(sources.load(), || {
                        format!(
                            "config from {:?}, then env {}*",
                            sources.files, sources.env_prefix
                        )
                    })?;
                serde_json::to_value(config::named_urls(&only.adaptors))?
            }
            AdaptorCmd::Add { name, url } => {
                let path = self.config_file()?;
                edit::edit_file(&path, |text| edit::add_adaptor(text, name, url))?;
                json!({ "added": name, "url": AdaptorConfig::normalize(url) })
            }
            AdaptorCmd::Del { name } => {
                let path = self.config_file()?;
                edit::edit_file(&path, |text| edit::del_adaptor(text, name))?;
                json!({ "removed": name })
            }
        })
    }

    /// The command, with the config it runs under.
    fn load(self) -> anyhow::Result<Ctx> {
        let sources = self.sources();
        let config: Config = anyhow::Context::with_context(sources.load(), || {
            format!(
                "config from {:?}, then env {}*",
                sources.files, sources.env_prefix
            )
        })?;
        Ok(Ctx {
            l1_tuning: config.l1_tuning(),
            adaptors: config.adaptor_urls(),
            session_adaptors: config.session_adaptors(),
            cmd: self.cmd,
            yes: self.yes,
            keys: config.keys,
            wallet_key: config.wallet_key,
            ref_script_host: config.ref_script_host,
            cardano: config.cardano,
            state: config.state,
        })
    }
}

/// A command and its config: what [`Ctx::run`] runs.
pub struct Ctx {
    cmd: Cmd,
    yes: bool,
    /// Signing keys, by name.
    keys: BTreeMap<String, SigningKey>,
    wallet_key: SigningKey,
    /// Adaptor urls (normalised), by name.
    adaptors: BTreeMap<String, String>,
    /// The same urls, as a session takes them.
    session_adaptors: AdaptorConfig,
    ref_script_host: Option<Address<Shelley>>,
    cardano: Option<crate::connector::Config>,
    l1_tuning: konduit_client::l1::Tuning,
    state: config::State,
}

/// The cheque book's path before `[state]`: refused rather than silently left behind.
const LEGACY_CHEQUE_BOOK: &str = ".konduit-cheque-book.cbor";

/// What to do about an adaptor the config lacks.
const ADD_ADAPTOR: &str = "add it with `adaptor add <name> <url>`";

pub fn confirm(prompt: &str) -> anyhow::Result<bool> {
    eprint!("\n{} [y/N] ", prompt);

    io::stderr().flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;

    if input.trim().is_empty() || input.trim().to_lowercase() == "n" {
        return Ok(false);
    }

    if input.trim().to_lowercase() == "y" {
        return Ok(true);
    }

    confirm(prompt)
}

/// Asks the user to pick one of `options`; `None` if they decline.
fn choose(prompt: &str, options: &[String]) -> anyhow::Result<Option<usize>> {
    eprintln!("\n{prompt}");
    for (i, option) in options.iter().enumerate() {
        eprintln!("  {}) {option}", i + 1);
    }
    loop {
        eprint!("choose 1-{} (empty to skip): ", options.len());
        io::stderr().flush()?;
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        let input = input.trim();
        if input.is_empty() {
            return Ok(None);
        }
        match input.parse::<usize>() {
            Ok(n) if (1..=options.len()).contains(&n) => return Ok(Some(n - 1)),
            _ => eprintln!("not an option"),
        }
    }
}

/// Declining is an error: a script that asked for something must not mistake "nothing happened"
/// for success.
fn declined() -> anyhow::Error {
    anyhow!("declined at the prompt; nothing further was done")
}

/// Like [`confirm`], but a no is an error.
fn confirm_or_decline(prompt: &str) -> anyhow::Result<()> {
    if confirm(prompt)? {
        Ok(())
    } else {
        Err(declined())
    }
}

pub fn prompt_if_incomplete(st: &squash::Response, auto_confirm: bool) -> anyhow::Result<bool> {
    if !auto_confirm && konduit_client::l2::needs_squash(st) {
        eprintln!("{}", serde_json::to_string_pretty(st)?);
        confirm_or_decline("Verify proposal and execute squash?")?;
        Ok(true)
    } else {
        Ok(auto_confirm)
    }
}

#[derive(Debug, clap::Subcommand)]
pub enum Cmd {
    /// Write a commented skeleton config (to `--config`, or `konduit-client.toml`). Never
    /// overwrites.
    Init,
    /// The named adaptors, in the config file. Edits keep its comments and layout.
    Adaptor(AdaptorArgs),
    /// Show own info: the keys, by name, and the wallet's key. Touches no network.
    Info,
    /// Where everything stands, in one call: wallet, adaptors, and each of our channels.
    ///
    /// The wallet's address and balance, the named adaptors, and each of our channels (all
    /// keys) on L1 and L2, with whether its adaptor knows it and, once closed, when `l1 step`
    /// will work (an estimate). Syncs with the chain and the adaptors first; one that can't be
    /// reached is reported, not fatal (without a chain, L1 is as cached). Signs nothing.
    Status,
    /// Ask a named adaptor (or, without one, every named adaptor) who it is, and cache the
    /// answer. Never writes the config.
    Sync {
        /// An adaptor's name (or its url, as configured).
        adaptor: Option<String>,
    },
    /// Choose which named adaptor serves a channel.
    Select {
        /// An adaptor's name (or its url, as configured).
        adaptor: String,
        #[command(flatten)]
        channel: ChannelArg,
    },
    /// What's been learned, and the activity logs.
    Cache(CacheArgs),
    /// The state files (`[state]`), in any format.
    State(state::StateArgs),
    /// Cardano L1 actions (channel lifecycle on-chain).
    L1(L1Args),
    /// Konduit server L2 actions.
    L2(L2Args),
}

/// Which of our channels a command acts on.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct ChannelArg {
    /// The channel's keytag (hex), or enough of its start to tell it apart; or `tag:<hex>` /
    /// `tag:@text`, its tag exactly (any of our keys). Default: the only open channel.
    #[arg(long, value_name = "KEYTAG_PREFIX|tag:TAG")]
    pub channel: Option<String>,
}

#[derive(Debug, clap::Args)]
pub struct AdaptorArgs {
    #[command(subcommand)]
    pub cmd: AdaptorCmd,
}

#[derive(Debug, clap::Subcommand)]
pub enum AdaptorCmd {
    /// The named adaptors and their urls, as configured (env included).
    List,
    /// Add `[adaptors.<name>]` to the config file. The name must be new.
    Add { name: String, url: String },
    /// Remove `[adaptors.<name>]` from the config file.
    Del { name: String },
}

#[derive(Debug, clap::Args)]
pub struct CacheArgs {
    #[command(subcommand)]
    pub cmd: CacheCmd,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum LogKind {
    L1,
    L2,
}

#[derive(Debug, clap::Subcommand)]
pub enum CacheCmd {
    /// Everything cached: adaptor info, and a snapshot per channel.
    Show,
    /// An activity log, oldest first.
    Log {
        which: LogKind,
        /// Only the latest this many.
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Drop log entries older than so many days.
    Gc {
        #[arg(long, default_value_t = 30)]
        older_than_days: u64,
    },
}

#[derive(Debug, clap::Args)]
pub struct L1Args {
    #[command(subcommand)]
    pub cmd: L1Cmd,
}

#[derive(Debug, clap::Subcommand)]
pub enum L1Cmd {
    /// Scan the chain for our channels and match each to the known adaptor serving it. Where
    /// that isn't exactly one, asks which (or, with `--yes`, says so).
    Channels,
    /// Open a channel with a named adaptor, on the terms it advertises.
    Open {
        /// The signing key (by name, under `[keys]`) that owns the channel. Default: the only
        /// key.
        #[arg(long)]
        key: Option<String>,
        /// Names the channel, with the key: hex, or text after `@` (`@demo`).
        #[arg(long)]
        tag: String,
        /// The adaptor (by name) to open with. Default: the only adaptor.
        #[arg(long)]
        adaptor: Option<String>,
        amount: u64,
    },
    /// Add funds to the channel, on top of whatever it already locks.
    Add {
        #[command(flatten)]
        channel: ChannelArg,
        amount: u64,
    },
    /// Close
    Close {
        #[command(flatten)]
        channel: ChannelArg,
    },
    /// Step the channel on, settling whatever the chain already allows.
    Step,
    /// Interactively stage steps on any channel our keys are party to (as consumer or
    /// adaptor), opens too; then build, sign and submit. What is offered follows from the
    /// keys held.
    Tx {
        /// JSON file of `keytag (hex) -> receipt`: what an adaptor claims with.
        #[arg(long)]
        receipts: Option<std::path::PathBuf>,
        /// JSON file of `label -> key (hex)`, to show keys by name.
        #[arg(long)]
        labels: Option<std::path::PathBuf>,
    },
}

#[derive(Debug, clap::Args)]
pub struct L2Args {
    #[command(subcommand)]
    pub cmd: L2Cmd,
}

#[derive(Debug, clap::Subcommand)]
pub enum L2Cmd {
    /// Show info about the server: the channel's adaptor, or the one given.
    Info {
        /// An adaptor, by name. Default: the channel's adaptor; with no channel known, the
        /// only adaptor.
        #[arg(long)]
        adaptor: Option<String>,
        #[command(flatten)]
        channel: ChannelArg,
    },
    /// Get a quote for a CLN invoice JSON object returned by the merchant
    Quote {
        #[arg(long)]
        invoice: String,
        #[command(flatten)]
        channel: ChannelArg,
    },
    /// Full workflow: Get quote -> Pay -> Squash using a CLN invoice
    Pay {
        #[arg(long)]
        invoice: String,
        #[command(flatten)]
        channel: ChannelArg,
    },
    /// Manually squash using the latest state
    Squash {
        #[command(flatten)]
        channel: ChannelArg,
    },
    /// Pay a payee through this konduit's cln rail: ask the payee for a
    /// invoice, then quote and pay with the rail's own instruction.
    #[cfg(feature = "cln")]
    Cln {
        /// The payee's url, where the invoice is asked for.
        #[arg(long)]
        payee: String,
        #[arg(long)]
        amount: u64,
        #[command(flatten)]
        channel: ChannelArg,
    },
    /// Pay a fixed BOLT11 invoice through this konduit's BLN rail.
    #[cfg(feature = "bln")]
    Bln {
        /// Signed BOLT11 invoice.
        #[arg(long)]
        invoice: String,
        /// Requested principal in lovelace, before quoted fees.
        #[arg(long)]
        amount: u64,
        #[command(flatten)]
        channel: ChannelArg,
    },
}

impl L2Cmd {
    /// The channel asked for, if any.
    fn channel(&self) -> Option<&str> {
        match self {
            Self::Info { channel, .. }
            | Self::Quote { channel, .. }
            | Self::Pay { channel, .. }
            | Self::Squash { channel } => channel.channel.as_deref(),
            #[cfg(feature = "cln")]
            Self::Cln { channel, .. } => channel.channel.as_deref(),
            #[cfg(feature = "bln")]
            Self::Bln { channel, .. } => channel.channel.as_deref(),
        }
    }
}

pub fn transport() -> Reqwest {
    http_client::transport::Reqwest::new(Some(web_time::Duration::from_secs(10)))
}

pub fn client_json(base_url: String) -> http_client::Client<Reqwest, codec::Json> {
    http_client::Client::new(transport(), codec::Json, base_url)
}

/// The chain connector for commands that never touch the chain: a session
/// wants one, and those commands have no use for it.
struct Offline;

fn offline() -> anyhow::Error {
    anyhow!("this command runs without a chain backend; use an `l1` command for chain access")
}

impl CardanoConnector for Offline {
    fn network(&self) -> Network {
        Network::MAINNET
    }

    async fn health(&self) -> anyhow::Result<String> {
        Err(offline())
    }

    async fn protocol_parameters(&self) -> anyhow::Result<ProtocolParameters> {
        Err(offline())
    }

    async fn utxos_at(
        &self,
        _payment: &Credential,
        _delegation: Option<&Credential>,
    ) -> anyhow::Result<BTreeMap<Input, Output>> {
        Err(offline())
    }

    async fn submit(&self, _transaction: &Transaction<ReadyForSigning>) -> anyhow::Result<()> {
        Err(offline())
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
    fn load<T>(path: &std::path::Path, forgiving: bool) -> anyhow::Result<(T, Self)>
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

/// A session that saves the cache when it is done with: it is only a snapshot, and a command
/// is one run. (The cheque book is not: it is recorded as it changes. The config is never
/// written by a session: the adaptors it knows come from the TOML.)
struct Kept<C: CardanoConnector> {
    session: Session<Arc<C>, Reqwest, Embedded<C>>,
    cache: Snapshot,
    history: Snapshot,
}

impl<C: CardanoConnector> std::ops::Deref for Kept<C> {
    type Target = Session<Arc<C>, Reqwest, Embedded<C>>;
    fn deref(&self) -> &Self::Target {
        &self.session
    }
}

impl<C: CardanoConnector> std::ops::DerefMut for Kept<C> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.session
    }
}

impl<C: CardanoConnector> Drop for Kept<C> {
    fn drop(&mut self) {
        if let Err(e) = self.cache.save(self.session.cache()) {
            tracing::warn!(
                path = %self.cache.path.display(),
                error = %format_args!("{e:#}"),
                "store.cache_save_failed"
            );
        }
        if let Err(e) = self.history.save(self.session.history()) {
            tracing::warn!(
                path = %self.history.path.display(),
                error = %format_args!("{e:#}"),
                "store.history_save_failed"
            );
        }
    }
}

type Sess<C> = Kept<C>;

fn now_ms() -> u64 {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .expect("time since the epoch")
        .as_millis() as u64
}

fn l1_amount(snapshot: &konduit_client::cache::Snapshot) -> u64 {
    snapshot.l1.as_ref().map_or(0, |l1| l1.amount)
}

fn l1_stage(snapshot: &konduit_client::cache::Snapshot) -> Option<&str> {
    snapshot.l1.as_ref().map(|l1| l1.stage.as_str())
}

/// The first few hex digits of a key: enough to recognise it.
fn vk_prefix(key: &konduit_core::VerifyingKey) -> String {
    key.to_string().chars().take(8).collect()
}

/// The cache only saves asking, so one that won't load is dropped, not mourned.
impl Ctx {
    /// The signing key named, or the only one. `flag` chooses (none: the command can't).
    fn key(
        &self,
        given: Option<&str>,
        flag: Option<&str>,
    ) -> anyhow::Result<(&String, &SigningKey)> {
        select::named(
            &self.keys,
            given,
            "signing key",
            flag,
            "add one under `[keys]`",
        )
    }

    /// The adaptor named, or the only one: its name and url.
    fn adaptor(&self, given: Option<&str>) -> anyhow::Result<(&String, &String)> {
        select::named(
            &self.adaptors,
            given,
            "adaptor",
            Some("adaptor"),
            ADD_ADAPTOR,
        )
    }

    /// The url of a named adaptor; a url is taken too, if it is one of theirs.
    fn adaptor_url(&self, name_or_url: &str) -> anyhow::Result<String> {
        if let Some(url) = self.adaptors.get(name_or_url) {
            return Ok(url.clone());
        }
        let url = AdaptorConfig::normalize(name_or_url);
        if self.adaptors.values().any(|u| *u == url) {
            return Ok(url);
        }
        Err(anyhow!("no adaptor `{name_or_url}`: {ADD_ADAPTOR}"))
    }

    /// The name an adaptor url is configured under.
    fn adaptor_name(&self, url: &str) -> Option<&str> {
        self.adaptors
            .iter()
            .find(|(_, u)| *u == url)
            .map(|(n, _)| n.as_str())
    }

    /// The name of one of our keys.
    fn key_name(&self, key: &konduit_core::VerifyingKey) -> Option<&str> {
        self.keys
            .iter()
            .find(|(_, k)| konduit_core::VerifyingKey::from(k.to_verification_key()) == *key)
            .map(|(n, _)| n.as_str())
    }

    /// The cached channels of our keys.
    fn our_channels<C: CardanoConnector>(&self, session: &Sess<C>) -> Vec<select::Candidate> {
        session
            .cache()
            .snapshots()
            .filter(|(keytag, _)| session.keyring().has(&keytag.split().0))
            .map(|(keytag, snapshot)| select::Candidate {
                keytag: keytag.clone(),
                key: self.key_name(&keytag.split().0).unwrap_or("?").to_string(),
                adaptor: self.adaptor_label(
                    &session
                        .cache()
                        .resolve(session.config(), keytag, &snapshot.adaptor_key),
                    &snapshot.adaptor_key,
                ),
                stage: snapshot.l1.as_ref().map(|l1| l1.stage.clone()),
            })
            .collect()
    }

    /// The channel asked for (by keytag prefix), or our only open one, as the cache knows
    /// them.
    fn channel<C: CardanoConnector>(
        &self,
        session: &Sess<C>,
        given: Option<&str>,
    ) -> Result<Keytag, select::NoChannel> {
        select::channel(&self.our_channels(session), given)
    }

    /// As [`Self::channel`], but if the cache shows none to choose, the chain is asked first.
    async fn channel_l1<C: CardanoConnector>(
        &self,
        session: &mut Sess<C>,
        given: Option<&str>,
    ) -> anyhow::Result<Keytag> {
        match self.channel(session, given) {
            Err(select::NoChannel::None(_)) => {
                let sync = session.sync_l1().await?;
                for (url, why) in &sync.unreachable {
                    eprintln!("could not reach {url}: {why}");
                }
                Ok(self.channel(session, given)?)
            }
            other => Ok(other?),
        }
    }

    /// The url of the adaptor serving `keytag`, settled in the cache: the key the channel
    /// names is matched against the `/info` of the named adaptors (asking those not yet heard
    /// from). A key no named adaptor has is an error saying which.
    async fn serving<C: CardanoConnector>(
        &self,
        session: &mut Sess<C>,
        keytag: &Keytag,
    ) -> anyhow::Result<String> {
        let snapshot = session
            .cache()
            .snapshot(keytag)
            .cloned()
            .ok_or_else(|| anyhow!("channel {keytag} is not known: run `l1 channels`"))?;
        if let Some(url) = snapshot.adaptor.as_deref()
            && session.config().contains(url)
        {
            return Ok(url.to_string());
        }
        for (name, url) in &self.adaptors {
            if session.cache().info(url).is_none()
                && let Err(e) = session.sync_info(url).await
            {
                eprintln!("{name} ({url}): {e:#}");
            }
        }
        let resolution = session
            .cache()
            .resolve(session.config(), keytag, &snapshot.adaptor_key);
        match resolution {
            Resolution::Unique(url) | Resolution::Kept(url) => {
                session.select(keytag, &url)?;
                Ok(url)
            }
            Resolution::Missing => Err(anyhow!(
                "channel {keytag} is with adaptor key {}, which no named adaptor has: {ADD_ADAPTOR}",
                snapshot.adaptor_key
            )),
            Resolution::Ambiguous(urls) => {
                let names: Vec<&str> = urls
                    .iter()
                    .map(|u| self.adaptor_name(u).unwrap_or(u))
                    .collect();
                Err(anyhow!(
                    "channel {keytag} is with adaptor key {}, which several named adaptors have ({}): choose one with `select <name>`",
                    snapshot.adaptor_key,
                    names.join(", ")
                ))
            }
        }
    }

    /// How a channel's adaptor reads to a person: its name, else `unknown <key prefix>`.
    fn adaptor_label(&self, resolution: &Resolution, key: &konduit_core::VerifyingKey) -> String {
        match resolution {
            Resolution::Unique(url) | Resolution::Kept(url) => {
                self.adaptor_name(url).unwrap_or(url).to_string()
            }
            Resolution::Ambiguous(_) => "ambiguous".to_string(),
            Resolution::Missing => format!("unknown {}", vk_prefix(key)),
        }
    }

    /// Runs the command. What it returns is the one JSON document written to stdout, by `main`, and
    /// only on success: so a failure leaves stdout empty. Text for a person goes to stderr.
    pub async fn run(&self) -> anyhow::Result<Report> {
        match &self.cmd {
            Cmd::Info => Ok(Report::Info {
                keys: self
                    .keys
                    .iter()
                    .map(|(name, key)| (name.clone(), key.to_verification_key().to_string()))
                    .collect(),
                wallet_key: self.wallet_key.to_verification_key().to_string(),
                wallet_address: self.wallet_address().map(|a| a.to_string()),
            }),
            Cmd::Status => self.run_status().await.map(|s| Report::Status(Box::new(s))),
            Cmd::Init | Cmd::Adaptor(_) => unreachable!("run by `Cli::run`, without a config"),
            Cmd::Sync { adaptor } => self
                .run_sync(adaptor.as_deref())
                .await
                .map(Report::Adaptors),
            Cmd::Select { adaptor, channel } => self
                .run_select(adaptor, channel.channel.as_deref())
                .await
                .map(Report::Doc),
            Cmd::Cache(args) => self.run_cache(args).map(Report::Doc),
            Cmd::State(args) => state::run(args, &self.state).map(Report::Raw),
            Cmd::L1(args) => self.run_l1(args).await,
            Cmd::L2(args) => self.run_l2(args).await,
        }
    }

    /// A session over what's kept on disk. The cheque book is recorded as it
    /// changes, before whatever it guards goes ahead; the cache is saved when the session is
    /// dropped.
    fn session<C: CardanoConnector>(&self, connector: C) -> anyhow::Result<Sess<C>> {
        let mut keyring = Keyring::new();
        for key in self.keys.values() {
            keyring.add(key.clone());
        }
        let (cache, cache_file) = Snapshot::load::<Cache>(&self.state.cache, true)?;
        let (history, history_file) = Snapshot::load::<History>(&self.state.history, true)?;
        let book_path = &self.state.cheque_book;
        if !book_path.exists() && std::path::Path::new(LEGACY_CHEQUE_BOOK).exists() {
            bail!(
                "found a cheque book at {LEGACY_CHEQUE_BOOK}, but `state.cheque_book` is {}: move it there (or point `state.cheque_book` at it)",
                book_path.display()
            );
        }
        let (book, append_book) =
            store::open(book_path.clone(), ChequeBook::default, ChequeBook::apply)?;

        let mut keeper = BookKeeper::new(book);
        keeper.on_change(append_book);

        // One connector, shared: the session reads the chain through it, and the wallet
        // submits through it.
        let connector = Arc::new(connector);
        let wallet = Embedded::with_key(connector.clone(), self.wallet_key.clone(), None);

        let mut session = Session::new(
            self.session_adaptors.clone(),
            cache,
            keeper,
            keyring,
            wallet,
            connector,
            |url| client_json(url.to_string()),
        )
        .with_history(history);
        session.set_l1_tuning(self.l1_tuning.clone());
        Ok(Kept {
            session,
            cache: cache_file,
            history: history_file,
        })
    }

    async fn run_sync(
        &self,
        adaptor: Option<&str>,
    ) -> anyhow::Result<BTreeMap<String, konduit_l2_dto::info::Response>> {
        let mut session = self.session(Offline)?;
        let named: Vec<(String, String)> = match adaptor {
            Some(given) => {
                let url = self.adaptor_url(given)?;
                let name = self.adaptor_name(&url).unwrap_or(given).to_string();
                vec![(name, url)]
            }
            None => self
                .adaptors
                .iter()
                .map(|(n, u)| (n.clone(), u.clone()))
                .collect(),
        };
        let mut failed = false;
        let mut adaptors = BTreeMap::new();
        for (name, url) in named {
            match session.sync_info(&url).await {
                Ok(info) => {
                    adaptors.insert(name, info);
                }
                Err(e) if adaptor.is_some() => return Err(e),
                Err(e) => {
                    failed = true;
                    eprintln!("{name} ({url}): {}", errors::line(&e));
                }
            }
        }
        if failed {
            eprintln!("some adaptors could not be reached");
        }
        Ok(adaptors)
    }

    /// The wallet's address, on the network `[cardano]` names (none without it). No network
    /// access.
    fn wallet_address(&self) -> Option<Address<Shelley>> {
        let network = self.cardano.as_ref()?.network()?;
        let vk = self.wallet_key.to_verification_key();
        Some(Address::new(
            NetworkId::from(network),
            Credential::from_key(Hash::<28>::new(vk)),
        ))
    }

    async fn run_select(&self, adaptor: &str, channel: Option<&str>) -> anyhow::Result<Value> {
        let url = self.adaptor_url(adaptor)?;
        let mut session = self.session(Offline)?;
        let keytag = self.channel(&session, channel)?;
        if session.cache().info(&url).is_none() {
            session.sync_info(&url).await?;
        }
        session.select(&keytag, &url)?;
        Ok(json!({ "keytag": keytag.to_string(), "selected": url }))
    }

    fn run_cache(&self, args: &CacheArgs) -> anyhow::Result<Value> {
        let mut session = self.session(Offline)?;
        Ok(match &args.cmd {
            CacheCmd::Show => serde_json::to_value(session.cache())?,
            CacheCmd::Log { which, limit } => {
                fn last<'a, E>(log: &'a [E], limit: &Option<usize>) -> &'a [E] {
                    &log[limit.map_or(0, |n| log.len().saturating_sub(n))..]
                }
                let l1 = matches!(which, LogKind::L1);
                let log: Vec<&Entry> = session
                    .history()
                    .entries()
                    .iter()
                    .filter(|e| e.event.is_l1() == l1)
                    .collect();
                serde_json::to_value(last(&log, limit))?
            }
            CacheCmd::Gc { older_than_days } => {
                let before = Duration::from_millis(now_ms())
                    .saturating_sub(Duration::from_secs(older_than_days * 24 * 60 * 60));
                json!({ "dropped": session.prune_history(before) })
            }
        })
    }

    async fn run_l1(&self, args: &L1Args) -> anyhow::Result<Report> {
        // A choice that can't be made fails before the chain is dialled.
        if let L1Cmd::Open { key, adaptor, .. } = &args.cmd {
            self.key(key.as_deref(), Some("key"))?;
            self.adaptor(adaptor.as_deref())?;
        }
        let cardano = self
            .cardano
            .as_ref()
            .ok_or_else(|| anyhow!("L1 commands need a `cardano` table in the config"))?;
        let mut session = self.session(cardano.connect().await?)?;
        if let Some(host) = &self.ref_script_host {
            session.set_host_address(host.clone());
        }

        if let L1Cmd::Tx { receipts, labels } = &args.cmd {
            return self
                .run_tx(&mut session, receipts.as_deref(), labels.as_deref())
                .await;
        }

        let tx = match &args.cmd {
            L1Cmd::Channels => return self.run_channels(&mut session).await.map(Report::Doc),
            L1Cmd::Tx { .. } => unreachable!("handled above"),
            L1Cmd::Open {
                key,
                tag,
                adaptor,
                amount,
            } => {
                let tag = Tag::from(
                    konduit_config::bytes::parse(tag).map_err(|e| anyhow!("--tag: {e}"))?,
                );
                let (_, key) = self.key(key.as_deref(), Some("key"))?;
                let (_, url) = self.adaptor(adaptor.as_deref())?;
                let vk = konduit_core::VerifyingKey::from(key.to_verification_key());
                session.open(url, &Keytag::new(&vk, &tag), *amount).await?
            }
            L1Cmd::Add { channel, amount } => {
                let keytag = self
                    .channel_l1(&mut session, channel.channel.as_deref())
                    .await?;
                session.add(&keytag, *amount).await?
            }
            L1Cmd::Close { channel } => {
                let keytag = self
                    .channel_l1(&mut session, channel.channel.as_deref())
                    .await?;
                session.close(&keytag).await?
            }
            L1Cmd::Step => {
                let (_, key) = self.key(None, None)?;
                session.step(&key.to_verification_key().into()).await?
            }
        };

        Ok(Report::Tx {
            tx_id: tx.txid.to_string(),
        })
    }

    /// `l1 tx`: stage interactively, pick, show, confirm, submit.
    async fn run_tx<C: CardanoConnector>(
        &self,
        session: &mut Sess<C>,
        receipts: Option<&std::path::Path>,
        labels: Option<&std::path::Path>,
    ) -> anyhow::Result<Report> {
        // Where the validator is, if not configured, an adaptor's info says.
        if self.ref_script_host.is_none() && session.cache().infos().next().is_none() {
            for (name, url) in &self.adaptors {
                if let Err(e) = session.sync_info(url).await {
                    eprintln!("{name} ({url}): {e:#}");
                }
            }
        }
        let mut queue = session.stage(None).await?;

        let mut names = prompt::Labels::default();
        for (url, info) in session.cache().infos() {
            let name = self.adaptor_name(url).unwrap_or(url);
            names.insert(name.to_string(), info.adaptor_key());
        }
        names.insert("wallet", self.wallet_key.to_verification_key().into());
        for (name, key) in &self.keys {
            names.insert(name.clone(), key.to_verification_key().into());
        }
        if let Some(path) = labels {
            names.load(path)?;
        }
        let receipts = match receipts {
            Some(path) => prompt::load_receipts(path)?,
            None => Default::default(),
        };

        prompt::stage(&mut queue, &names, &receipts, |key| {
            session.keyring().has(key)
        })?;
        if !queue.has_staged() {
            return Err(declined());
        }
        queue.pick(konduit_client::l1::window(session.l1_tuning().window))?;
        prompt::preview(&queue, &names);
        if !self.yes && !prompt::confirm_submit()? {
            return Err(declined());
        }
        let tx = session.submit(queue).await?;
        Ok(Report::Tx {
            tx_id: tx.txid.to_string(),
        })
    }

    async fn run_channels<C: CardanoConnector>(
        &self,
        session: &mut Sess<C>,
    ) -> anyhow::Result<Value> {
        let sync = session.sync_l1().await?;

        for (url, why) in &sync.unreachable {
            eprintln!("could not reach {url}: {why}");
        }
        for status in &sync.channels {
            match &status.resolution {
                Resolution::Unique(_) | Resolution::Kept(_) => {}
                Resolution::Missing => eprintln!(
                    "channel {} is with adaptor key {}, which no named adaptor has: {ADD_ADAPTOR}",
                    status.keytag, status.adaptor_key
                ),
                Resolution::Ambiguous(urls) => {
                    let prompt = format!(
                        "channel {} is with adaptor {:?}, which several known adaptors claim to be:",
                        status.keytag, status.adaptor_key
                    );
                    if self.yes {
                        eprintln!("{prompt} {urls:?}; select one with `select`");
                    } else if let Some(i) = choose(&prompt, urls)? {
                        session.select(&status.keytag, &urls[i])?;
                    }
                }
            }
        }
        // Each as the library reports it, with its adaptor by name (or `unknown <key>`).
        let mut out = Vec::new();
        for status in &sync.channels {
            let mut value = serde_json::to_value(status)?;
            if let Value::Object(fields) = &mut value {
                fields.insert(
                    "adaptor".to_string(),
                    json!(self.adaptor_label(&status.resolution, &status.adaptor_key)),
                );
            }
            out.push(value);
        }
        Ok(Value::Array(out))
    }

    /// Squashes what the adaptor now holds for us, asking first if it's not
    /// plainly complete. The inbound leg is resolved by squash either way: a
    /// pending payment's secret arrives as an unlocked cheque in the proposal.
    /// Returns the locks squashed.
    async fn settle(
        &self,
        session: &mut Sess<Offline>,
        keytag: &Keytag,
    ) -> anyhow::Result<Vec<konduit_core::Lock>> {
        let res = session.squash_status(keytag).await?;
        let and_confirm = prompt_if_incomplete(&res, self.yes)?;
        Ok(locks_of(
            session.apply_squash(keytag, res, and_confirm).await?,
        ))
    }

    /// What a person should see of a quote, on stderr.
    fn say_quote(quote: &konduit_l2_dto::quote::Response) {
        eprintln!("quote: {}", output::quote_text(quote));
    }

    async fn run_l2(&self, args: &L2Args) -> anyhow::Result<Report> {
        let mut session = self.session(Offline)?;

        let given = args.cmd.channel();
        if let L2Cmd::Info { adaptor, .. } = &args.cmd {
            // The adaptor given; else the channel's; with no channel known (and none asked
            // for), the only adaptor.
            let url = match (adaptor, self.channel(&session, given)) {
                (Some(name), _) => self.adaptor(Some(name))?.1.clone(),
                (None, Ok(keytag)) => self.serving(&mut session, &keytag).await?,
                (None, Err(select::NoChannel::None(_))) if given.is_none() => {
                    self.adaptor(None)?.1.clone()
                }
                (None, Err(e)) => return Err(e.into()),
            };
            let name = self.adaptor_name(&url).unwrap_or(&url).to_string();
            let info = session
                .sync_info(&url)
                .await
                .map_err(|e| errors::asking(&e, &name, &url))?;
            return Ok(Report::Adaptor(Box::new(output::Named { name, url, info })));
        }
        let tag = &self.channel(&session, given)?;
        let url = self.serving(&mut session, tag).await?;
        let (key, label) = (tag.split().0, select::tag_label(&tag.split().1));
        let on = errors::OnChannel {
            tag: &label,
            key: self.key_name(&key).unwrap_or("?"),
            adaptor: self.adaptor_name(&url).unwrap_or(&url),
        };
        self.run_l2_on(&mut session, tag, &args.cmd)
            .await
            .map_err(|e| errors::explain(e, &on))
    }

    /// An L2 command on channel `tag`, its adaptor settled.
    async fn run_l2_on(
        &self,
        session: &mut Sess<Offline>,
        tag: &Keytag,
        cmd: &L2Cmd,
    ) -> anyhow::Result<Report> {
        Ok(match cmd {
            L2Cmd::Info { .. } => unreachable!("handled above"),

            // Paying the adaptor itself: konduit's own reserved name,
            // and no instruction to write.
            L2Cmd::Quote { invoice, .. } => {
                let invoice: konduit_client::rail::cln::invoice::Response =
                    serde_json::from_str(invoice)?;
                let quote = session
                    .quote(tag, RESERVED_NAME, invoice.amount, Vec::new())
                    .await?;
                Report::Doc(serde_json::to_value(&quote)?)
            }

            L2Cmd::Pay { invoice, .. } => {
                let invoice: konduit_client::rail::cln::invoice::Response =
                    serde_json::from_str(invoice)?;
                let null_squash = false;
                let quote = session
                    .quote_to_pay(tag, RESERVED_NAME, invoice.amount, Vec::new())
                    .await?;

                Self::say_quote(&quote);
                if !self.yes {
                    confirm_or_decline("Proceed with payment?")?;
                }

                konduit_client::rail::cln::ensure_unexpired(&invoice)?;
                let outcome = session
                    .commit(tag, RESERVED_NAME, invoice.lock, &quote, Vec::new())
                    .await?;

                let squashed = self.settle(session, tag).await?;
                Report::Paid {
                    null_squash,
                    quote,
                    outcome,
                    squashed,
                }
            }

            L2Cmd::Squash { .. } => {
                let (res, null) = session.null_squash(tag).await?;
                let null_squash = null != konduit_client::l2::SquashOutcome::Unchanged;
                let and_confirm = prompt_if_incomplete(&res, self.yes)?;
                let squashed = locks_of(session.apply_squash(tag, res, and_confirm).await?);
                Report::Squashed {
                    null_squash,
                    squashed,
                }
            }

            #[cfg(feature = "cln")]
            L2Cmd::Cln { payee, amount, .. } => {
                use konduit_client::rail::cln;

                // The invoice comes from the payee, not from the konduit
                // this client has a channel with.
                let invoice = cln::request_invoice(&client_json(payee.clone()), *amount)
                    .await
                    .map_err(|e| {
                        errors::NotAdaptor(format!(
                            "asking payee {payee} for an invoice: {}",
                            errors::line(&e)
                        ))
                    })?;
                let instruction = cln::quote_instruction(invoice.payee)?;
                let null_squash = false;
                let quote = session
                    .quote_to_pay(tag, cln::RAIL, invoice.amount, instruction)
                    .await?;

                Self::say_quote(&quote);
                if !self.yes {
                    confirm_or_decline("Proceed with payment?")?;
                }

                cln::ensure_unexpired(&invoice)?;
                let commit = cln::commit_instruction(invoice.payee, invoice.amount)?;
                let outcome = session
                    .commit(tag, cln::RAIL, invoice.lock, &quote, commit)
                    .await?;

                let squashed = self.settle(session, tag).await?;
                Report::Paid {
                    null_squash,
                    quote,
                    outcome,
                    squashed,
                }
            }

            #[cfg(feature = "bln")]
            L2Cmd::Bln {
                invoice, amount, ..
            } => {
                use konduit_client::rail::bln;
                use std::str::FromStr;

                let parsed = bln_sdk::types::Invoice::from_str(invoice)?;
                let instruction = bln::quote_instruction(invoice.clone())?;
                let null_squash = false;
                let quote = session
                    .quote_to_pay(tag, bln::RAIL, *amount, instruction)
                    .await?;

                eprintln!("Requested inbound principal: {}", output::ada(*amount));
                eprintln!("BLN principal: {} msat", parsed.amount_msat);
                Self::say_quote(&quote);
                if !self.yes {
                    confirm_or_decline("Commit this bounded Lightning payment?")?;
                }

                let commit = bln::commit_instruction(invoice.clone())?;
                let outcome = session
                    .commit(tag, bln::RAIL, Lock(parsed.payment_hash), &quote, commit)
                    .await?;

                let squashed = self.settle(session, tag).await?;
                Report::Paid {
                    null_squash,
                    quote,
                    outcome,
                    squashed,
                }
            }
        })
    }

    /// `status`: syncs with the chain (if it can be asked: else the cache stands in) and with
    /// every named adaptor, then reports. Signs and submits nothing.
    async fn run_status(&self) -> anyhow::Result<status::Status> {
        let connected = match &self.cardano {
            None => Err("no `cardano` table in the config".to_string()),
            Some(cardano) => cardano.connect().await.map_err(|e| format!("{e:#}")),
        };
        match connected {
            Ok(connector) => {
                let vk = self.wallet_key.to_verification_key();
                let payment = Credential::from_key(Hash::<28>::new(vk));
                let lovelace = match connector.utxos_at(&payment, None).await {
                    Ok(utxos) => Some(utxos.values().map(|o| o.value().lovelace()).sum()),
                    Err(e) => {
                        eprintln!("wallet balance: {e:#}");
                        None
                    }
                };
                self.status_of(self.session(connector)?, None, lovelace)
                    .await
            }
            Err(why) => {
                self.status_of(self.session(Offline)?, Some(why), None)
                    .await
            }
        }
    }

    async fn status_of<C: CardanoConnector>(
        &self,
        mut session: Sess<C>,
        mut l1_error: Option<String>,
        lovelace: Option<u64>,
    ) -> anyhow::Result<status::Status> {
        // Every named adaptor, asked afresh: which answer is part of the report.
        let mut adaptors = BTreeMap::new();
        for (name, url) in &self.adaptors {
            let error = session.sync_info(url).await.err().map(|e| errors::line(&e));
            let adaptor = status::Adaptor {
                url: url.clone(),
                reachable: error.is_none(),
                error,
            };
            adaptors.insert(name.clone(), adaptor);
        }
        let up: Vec<String> = adaptors
            .values()
            .filter(|a| a.reachable)
            .map(|a| a.url.clone())
            .collect();

        // The datum's stage (for when a step works) comes only from the chain.
        let mut stages = BTreeMap::new();
        if l1_error.is_none() {
            match session.sync_l1().await {
                Ok(sync) => {
                    for c in sync.channels {
                        stages.insert(c.keytag, c.datum_stage);
                    }
                }
                Err(e) => l1_error = Some(format!("{e:#}")),
            }
        }

        let keytags: Vec<Keytag> = self
            .our_channels(&session)
            .into_iter()
            .map(|c| c.keytag)
            .collect();
        let now = now_ms();
        let mut channels = Vec::new();
        for keytag in keytags {
            let Some(snapshot) = session.cache().snapshot(&keytag).cloned() else {
                continue;
            };
            let resolution =
                session
                    .cache()
                    .resolve(session.config(), &keytag, &snapshot.adaptor_key);
            let mut l2_error = None;
            let l2_status = match resolution.adaptor() {
                None if matches!(resolution, Resolution::Ambiguous(_)) => {
                    status::L2Status::AdaptorAmbiguous
                }
                None => status::L2Status::AdaptorUnknown,
                Some(url) if !up.iter().any(|u| u == url) => status::L2Status::AdaptorUnreachable,
                Some(url) => {
                    let asked = match session.select(&keytag, url) {
                        Ok(()) => session.observe_l2(&keytag).await.map(|_| ()),
                        Err(e) => Err(e),
                    };
                    match asked {
                        Ok(()) => status::L2Status::Fetched,
                        // The adaptor's words for a channel it has no record of.
                        Err(e)
                            if matches!(
                                konduit_client::adaptor::Error::of(&e),
                                Some(konduit_client::adaptor::Error::NoChannel)
                            ) =>
                        {
                            status::L2Status::NotSeen
                        }
                        // ... and for one it knows, but holds no squash of yet.
                        Err(e) if konduit_client::l2::is_no_receipt(&e) => {
                            status::L2Status::NoSquash
                        }
                        Err(e) => {
                            l2_error = Some(errors::line(&e));
                            status::L2Status::Failed
                        }
                    }
                }
            };
            let snapshot = session
                .cache()
                .snapshot(&keytag)
                .cloned()
                .unwrap_or(snapshot);
            let tag = keytag.split().1;
            channels.push(status::Channel {
                keytag: keytag.to_string(),
                key: self.key_name(&keytag.split().0).unwrap_or("?").to_string(),
                tag: tag.to_string(),
                tag_text: select::tag_text(&tag).map(str::to_string),
                adaptor: self.adaptor_label(&resolution, &snapshot.adaptor_key),
                l1: snapshot.l1.as_ref().map(|l1| status::L1 {
                    stage: l1.stage.clone(),
                    amount: l1.amount,
                }),
                l2: snapshot.l2.as_ref().map(|l2| status::L2 {
                    squash_amount: l2.squash.amount(),
                    squash_index: l2.squash.index(),
                    held: l2.held,
                    spendable: match stages.get(&keytag) {
                        Some(stage) => status::spendable(stage, l1_amount(&snapshot), l2),
                        // From the cache: no datum, so no `subbed` to count.
                        None if l1_stage(&snapshot) == Some("Opened") => snapshot.spendable(),
                        None => None,
                    },
                    seen_at_ms: u64::from(l2.seen_at),
                }),
                l2_status,
                l2_error,
                step: stages.get(&keytag).and_then(|stage| {
                    status::step(stage, Duration::from_millis(now), self.l1_tuning.window)
                }),
            });
        }

        Ok(status::Status {
            wallet: status::Wallet {
                address: self.wallet_address().map(|a| a.to_string()),
                lovelace,
            },
            adaptors,
            l1_source: if l1_error.is_none() {
                status::Source::Chain
            } else {
                status::Source::Cache
            },
            l1_error,
            channels,
        })
    }
}

/// The locks a squash took in (interim, until outputs carry the outcome).
fn locks_of(outcome: konduit_client::l2::SquashOutcome) -> Vec<konduit_core::Lock> {
    match outcome {
        konduit_client::l2::SquashOutcome::Squashed { locks, .. } => locks,
        konduit_client::l2::SquashOutcome::Unchanged => vec![],
    }
}
