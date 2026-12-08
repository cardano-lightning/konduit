use crate::prompt;
use anyhow::anyhow;
use cardano_connector::CardanoConnector;
use cardano_sdk::{
    Address, Credential, Input, Network, Output, ProtocolParameters, SigningKey, Transaction,
    address::kind::Shelley, transaction::state::ReadyForSigning,
};
use cardano_wallet::Embedded;
use clap::Parser;
use http_client::{codec, transport};
use konduit_client::{
    book_keeper::{BookKeeper, ChequeBook},
    cache::{Cache, Resolution},
    config::Config as AdaptorConfig,
    history::{History, L1Entry, L2Entry},
    keyring::Keyring,
    session::Session,
};
#[cfg(feature = "bln")]
use konduit_core::Lock;
use konduit_core::{Duration, Keytag, SquashBody, Tag};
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
    output::{Format, Report},
    store,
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
    /// The command, with the config it runs under.
    pub fn load(self) -> anyhow::Result<Ctx> {
        let sources = self.config.sources(
            std::path::Path::new(config::DEFAULT_FILE),
            config::ENV_PREFIX,
        );
        let config: Config = anyhow::Context::with_context(sources.load(), || {
            format!(
                "config from {:?}, then env {}*",
                sources.files, sources.env_prefix
            )
        })?;
        Ok(Ctx {
            l1_tuning: config.l1_tuning(),
            cmd: self.cmd,
            yes: self.yes,
            signing_key: config.signing_key,
            wallet_key: config.wallet_key,
            tag: config.tag,
            server_url: config.server_url,
            ref_script_host: config.ref_script_host,
            cardano: config.cardano,
            config: config.store.config,
            cache: config.store.cache,
            cheque_book: config.store.cheque_book,
        })
    }
}

/// A command and its config: what [`Ctx::run`] runs.
pub struct Ctx {
    cmd: Cmd,
    yes: bool,
    signing_key: SigningKey,
    wallet_key: Option<SigningKey>,
    tag: Tag,
    server_url: Option<String>,
    ref_script_host: Option<Address<Shelley>>,
    cardano: Option<crate::connector::Config>,
    l1_tuning: konduit_client::l1::Tuning,
    /// Where the adaptors we know are kept.
    config: PathBuf,
    cache: PathBuf,
    cheque_book: PathBuf,
}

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
    /// Show own info. Derived locally from the signing key/tag; touches no network.
    Info,
    /// The adaptors we know.
    Config(ConfigArgs),
    /// Ask an adaptor (or, without a url, every known adaptor) who it is, and cache the answer.
    Sync { url: Option<String> },
    /// Choose which known adaptor serves this channel (`tag`).
    Select { url: String },
    /// What's been learned, and the activity logs.
    Cache(CacheArgs),
    /// Cardano L1 actions (channel lifecycle on-chain).
    L1(L1Args),
    /// Konduit server L2 actions.
    L2(L2Args),
}

#[derive(Debug, clap::Args)]
pub struct ConfigArgs {
    #[command(subcommand)]
    pub cmd: ConfigCmd,
}

#[derive(Debug, clap::Subcommand)]
pub enum ConfigCmd {
    /// The known adaptors.
    List,
    /// Know an adaptor, by its url.
    Add { url: String },
    /// Forget an adaptor, and everything cached of it.
    Del { url: String },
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
    /// Open a channel with the adaptor at `server_url`, on the terms it advertises.
    Open { amount: u64 },
    /// Add funds to the channel, on top of whatever it already locks.
    Add { amount: u64 },
    /// Close
    Close,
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
    /// Show info about the server
    Info,
    /// Get a quote for a CLN invoice JSON object returned by the merchant
    Quote {
        #[arg(long)]
        invoice: String,
    },
    /// Full workflow: Get quote -> Pay -> Squash using a CLN invoice
    Pay {
        #[arg(long)]
        invoice: String,
    },
    /// Manually squash using the latest state
    Squash,
    /// Pay a payee through this konduit's cln rail: ask the payee for a
    /// invoice, then quote and pay with the rail's own instruction.
    #[cfg(feature = "cln")]
    Cln {
        /// The payee's url, where the invoice is asked for.
        #[arg(long)]
        payee: String,
        #[arg(long)]
        amount: u64,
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
    },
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
    loaded: Vec<u8>,
}

impl Snapshot {
    /// Loads the snapshot at `path`, or `T::default()` if there is none. One that won't decode
    /// is dropped if `forgiving` (it only saves asking), else refused (it's the user's).
    fn load<T>(path: &std::path::Path, forgiving: bool) -> anyhow::Result<(T, Self)>
    where
        T: Default + minicbor::Encode<()> + for<'b> minicbor::Decode<'b, ()>,
    {
        let empty = || {
            let value = T::default();
            let loaded = minicbor::to_vec(&value).unwrap_or_default();
            (value, loaded)
        };
        let (value, loaded) = match std::fs::read(path) {
            Ok(bytes) => match minicbor::decode::<T>(&bytes) {
                Ok(value) => (value, bytes),
                Err(e) if forgiving => {
                    tracing::warn!(path = %path.display(), error = %e, "store.discarded");
                    empty()
                }
                Err(e) => return Err(anyhow!("{} is unreadable: {e}", path.display())),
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
                loaded,
            },
        ))
    }

    fn save<T: minicbor::Encode<()>>(&self, value: &T) -> anyhow::Result<()> {
        let bytes = minicbor::to_vec(value).map_err(|e| anyhow!("{e}"))?;
        if bytes == self.loaded {
            return Ok(());
        }
        store::write_atomic(&self.path, &bytes)
    }
}

/// A session that saves the config and the cache when it is done with: they are only
/// snapshots, and a command is one run. (The cheque book is not: it is recorded as it
/// changes.)
struct Kept<C: CardanoConnector> {
    session: Session<Arc<C>, Reqwest, Embedded<C>>,
    config: Snapshot,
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
        if let Err(e) = self.config.save(self.session.config()) {
            tracing::error!(
                path = %self.config.path.display(),
                error = %format_args!("{e:#}"),
                "store.config_save_failed"
            );
        }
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

/// The cache only saves asking, so one that won't load is dropped, not mourned.
impl Ctx {
    /// The channel the config names: our key, and `tag`.
    fn keytag(&self) -> Keytag {
        let vk = self.signing_key.to_verification_key();
        Keytag::new(&konduit_core::VerifyingKey::from(vk), &self.tag)
    }

    /// Runs the command. What it returns is the one JSON document written to stdout, by `main`, and
    /// only on success: so a failure leaves stdout empty. Text for a person goes to stderr.
    pub async fn run(&self) -> anyhow::Result<Report> {
        match &self.cmd {
            Cmd::Info => {
                let vk = self.signing_key.to_verification_key();
                let keytag = Keytag::new(&konduit_core::VerifyingKey::from(vk), &self.tag);
                Ok(Report::Info {
                    verification_key: vk.to_string(),
                    keytag: keytag.to_string(),
                })
            }
            Cmd::Config(args) => self.run_config(args).map(Report::Doc),
            Cmd::Sync { url } => self.run_sync(url.as_deref()).await.map(Report::Doc),
            Cmd::Select { url } => self.run_select(url).await.map(Report::Doc),
            Cmd::Cache(args) => self.run_cache(args).map(Report::Doc),
            Cmd::L1(args) => self.run_l1(args).await,
            Cmd::L2(args) => self.run_l2(args).await,
        }
    }

    /// A session over what's kept on disk. The cheque book is recorded as it
    /// changes, before whatever it guards goes ahead; the config and the cache are saved when
    /// the session is dropped.
    fn session<C: CardanoConnector>(&self, connector: C) -> anyhow::Result<Sess<C>> {
        let mut keyring = Keyring::new();
        keyring.add(self.signing_key.clone());
        let (config, config_file) = Snapshot::load::<AdaptorConfig>(&self.config, false)?;
        let (cache, cache_file) = Snapshot::load::<Cache>(&self.cache, true)?;
        // Beside the cache until the config names it.
        let history_path = self.cache.with_extension("history.cbor");
        let (history, history_file) = Snapshot::load::<History>(&history_path, true)?;
        let (book, append_book) = store::open(
            self.cheque_book.clone(),
            ChequeBook::default,
            ChequeBook::apply,
        )?;

        let mut keeper = BookKeeper::new(book);
        keeper.on_change(append_book);

        // One connector, shared: the session reads the chain through it, and the wallet
        // submits through it.
        let connector = Arc::new(connector);
        let wallet = Embedded::with_key(
            connector.clone(),
            self.wallet_key
                .clone()
                .unwrap_or_else(|| self.signing_key.clone()),
            None,
        );

        let mut session = Session::new(config, cache, keeper, keyring, wallet, connector, |url| {
            client_json(url.to_string())
        })
        .with_history(history);
        session.set_l1_tuning(self.l1_tuning.clone());
        Ok(Kept {
            session,
            config: config_file,
            cache: cache_file,
            history: history_file,
        })
    }

    /// `server_url`, if set: known (added if new), asked who it is, and returned.
    async fn use_server_url<C: CardanoConnector>(
        &self,
        session: &mut Sess<C>,
    ) -> anyhow::Result<Option<String>> {
        let Some(url) = &self.server_url else {
            return Ok(None);
        };
        let url = AdaptorConfig::normalize(url);
        if !session.config().contains(&url) {
            eprintln!("adding {url} to the config");
            session.add_adaptor(&url)?;
        }
        session.sync_info(&url).await?;
        Ok(Some(url))
    }

    fn run_config(&self, args: &ConfigArgs) -> anyhow::Result<Value> {
        let mut session = self.session(Offline)?;
        Ok(match &args.cmd {
            ConfigCmd::List => serde_json::to_value(session.config())?,
            ConfigCmd::Add { url } => {
                session.add_adaptor(url)?;
                json!({ "added": url })
            }
            ConfigCmd::Del { url } => {
                session.del_adaptor(url)?;
                json!({ "removed": url })
            }
        })
    }

    async fn run_sync(&self, url: Option<&str>) -> anyhow::Result<Value> {
        let mut session = self.session(Offline)?;
        let urls: Vec<String> = match url {
            Some(url) => vec![url.to_string()],
            None => session.config().urls().to_vec(),
        };
        let mut failed = false;
        let mut adaptors = serde_json::Map::new();
        for url in urls {
            match session.sync_info(&url).await {
                Ok(info) => {
                    adaptors.insert(url, serde_json::to_value(&info)?);
                }
                Err(e) if url_given(&self.cmd) => return Err(e),
                Err(e) => {
                    failed = true;
                    eprintln!("{url}: {e:#}");
                }
            }
        }
        if failed {
            eprintln!("some adaptors could not be reached");
        }
        Ok(Value::Object(adaptors))
    }

    async fn run_select(&self, url: &str) -> anyhow::Result<Value> {
        let mut session = self.session(Offline)?;
        if session.cache().info(url).is_none() {
            session.sync_info(url).await?;
        }
        session.select(&self.keytag(), url)?;
        Ok(json!({ "keytag": self.keytag().to_string(), "selected": url }))
    }

    fn run_cache(&self, args: &CacheArgs) -> anyhow::Result<Value> {
        let mut session = self.session(Offline)?;
        Ok(match &args.cmd {
            CacheCmd::Show => serde_json::to_value(session.cache())?,
            CacheCmd::Log { which, limit } => {
                fn last<'a, E>(log: &'a [E], limit: &Option<usize>) -> &'a [E] {
                    &log[limit.map_or(0, |n| log.len().saturating_sub(n))..]
                }
                match which {
                    LogKind::L1 => {
                        let log: &[L1Entry] = session.history().l1_log();
                        serde_json::to_value(last(log, limit))?
                    }
                    LogKind::L2 => {
                        let log: &[L2Entry] = session.history().l2_log();
                        serde_json::to_value(last(log, limit))?
                    }
                }
            }
            CacheCmd::Gc { older_than_days } => {
                let before = Duration::from_millis(now_ms())
                    .saturating_sub(Duration::from_secs(older_than_days * 24 * 60 * 60));
                json!({ "dropped": session.gc_history(before) })
            }
        })
    }

    async fn run_l1(&self, args: &L1Args) -> anyhow::Result<Report> {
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
            L1Cmd::Open { amount } => {
                let url = self
                    .use_server_url(&mut session)
                    .await?
                    .ok_or_else(|| anyhow!("`server_url` is required to open a channel"))?;
                session.open(&url, &self.keytag(), *amount).await?
            }
            L1Cmd::Add { amount } => {
                self.serve_with_server_url(&mut session).await?;
                session.add(&self.keytag(), *amount).await?
            }
            L1Cmd::Close => {
                self.serve_with_server_url(&mut session).await?;
                session.close(&self.keytag()).await?
            }
            L1Cmd::Step => {
                self.use_server_url(&mut session).await?;
                session.step(&self.keytag().split().0).await?
            }
        };

        Ok(Report::Tx {
            tx_id: tx.to_string(),
        })
    }

    /// `l1 tx`: stage interactively, pick, show, confirm, submit.
    async fn run_tx<C: CardanoConnector>(
        &self,
        session: &mut Sess<C>,
        receipts: Option<&std::path::Path>,
        labels: Option<&std::path::Path>,
    ) -> anyhow::Result<Report> {
        let url = self.use_server_url(session).await?;
        let mut queue = session.stage(url.as_deref()).await?;

        let mut names = prompt::Labels::default();
        for (url, info) in session.cache().infos() {
            names.insert(url.clone(), info.adaptor_key());
        }
        if let Some(wallet) = &self.wallet_key {
            names.insert("wallet", wallet.to_verification_key().into());
        }
        names.insert("me", self.signing_key.to_verification_key().into());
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
            tx_id: tx.to_string(),
        })
    }

    /// If `server_url` is set, it is the adaptor that serves this channel.
    async fn serve_with_server_url<C: CardanoConnector>(
        &self,
        session: &mut Sess<C>,
    ) -> anyhow::Result<()> {
        if let Some(url) = self.use_server_url(session).await? {
            session.select(&self.keytag(), &url)?;
        }
        Ok(())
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
                    "channel {} is with adaptor {:?}, which no known adaptor is: add its url with `config add`",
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
        Ok(serde_json::to_value(&sync.channels)?)
    }

    /// Squashes what the adaptor now holds for us, asking first if it's not
    /// plainly complete. The inbound leg is resolved by squash either way: a
    /// pending payment's secret arrives as an unlocked cheque in the proposal.
    /// Returns the locks squashed.
    async fn settle(&self, session: &mut Sess<Offline>) -> anyhow::Result<Vec<konduit_core::Lock>> {
        let res = session.squash_status(&self.keytag()).await?;
        let and_confirm = prompt_if_incomplete(&res, self.yes)?;
        session.apply_squash(&self.keytag(), res, and_confirm).await
    }

    /// What a person should see of a quote, on stderr.
    fn say_quote(quote: &konduit_l2_dto::quote::Response) {
        eprintln!(
            "quote: amount {} lovelace (fee {}), cheque index {}, timeout {} ms",
            quote.amount, quote.fee, quote.index, quote.relative_timeout
        );
    }

    async fn run_l2(&self, args: &L2Args) -> anyhow::Result<Report> {
        let mut session = self.session(Offline)?;
        let url = self.use_server_url(&mut session).await?;

        if let L2Cmd::Info = &args.cmd {
            let url = url.ok_or_else(|| anyhow!("`server_url` is required for `l2 info`"))?;
            let info = session.sync_info(&url).await?;
            return Ok(Report::Doc(serde_json::to_value(&info)?));
        }
        // The config names an adaptor and a tag: so that adaptor serves this channel.
        if let Some(url) = &url {
            session.select(&self.keytag(), url)?;
        }
        let tag = &self.keytag();

        Ok(match &args.cmd {
            L2Cmd::Info => unreachable!("handled above"),

            // Paying the adaptor itself: konduit's own reserved name,
            // and no instruction to write.
            L2Cmd::Quote { invoice } => {
                let invoice: konduit_client::rail::cln::invoice::Response =
                    serde_json::from_str(invoice)?;
                let quote = session
                    .quote(tag, RESERVED_NAME, invoice.amount, Vec::new())
                    .await?;
                Report::Doc(serde_json::to_value(&quote)?)
            }

            L2Cmd::Pay { invoice } => {
                let invoice: konduit_client::rail::cln::invoice::Response =
                    serde_json::from_str(invoice)?;
                let quote = session
                    .quote(tag, RESERVED_NAME, invoice.amount, Vec::new())
                    .await?;

                Self::say_quote(&quote);
                if !self.yes {
                    confirm_or_decline("Proceed with payment?")?;
                }

                konduit_client::rail::cln::ensure_unexpired(&invoice)?;
                let outcome = session
                    .commit(tag, RESERVED_NAME, invoice.lock, &quote, Vec::new())
                    .await?;

                let squashed = self.settle(&mut session).await?;
                Report::Paid {
                    quote,
                    outcome,
                    squashed,
                }
            }

            L2Cmd::Squash => {
                let res = session.squash(tag, SquashBody::default()).await?;
                let and_confirm = prompt_if_incomplete(&res, self.yes)?;
                let squashed = session.apply_squash(tag, res, and_confirm).await?;
                Report::Squashed { squashed }
            }

            #[cfg(feature = "cln")]
            L2Cmd::Cln { payee, amount } => {
                use konduit_client::rail::cln;

                // The invoice comes from the payee, not from the konduit
                // this client has a channel with.
                let invoice = cln::request_invoice(&client_json(payee.clone()), *amount).await?;
                let instruction = cln::quote_instruction(invoice.payee)?;
                let quote = session
                    .quote(tag, cln::RAIL, invoice.amount, instruction)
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

                let squashed = self.settle(&mut session).await?;
                Report::Paid {
                    quote,
                    outcome,
                    squashed,
                }
            }

            #[cfg(feature = "bln")]
            L2Cmd::Bln { invoice, amount } => {
                use konduit_client::rail::bln;
                use std::str::FromStr;

                let parsed = bln_sdk::types::Invoice::from_str(invoice)?;
                let instruction = bln::quote_instruction(invoice.clone())?;
                let quote = session.quote(tag, bln::RAIL, *amount, instruction).await?;

                eprintln!("Requested inbound principal: {amount} lovelace");
                eprintln!("BLN principal: {} msat", parsed.amount_msat);
                Self::say_quote(&quote);
                if !self.yes {
                    confirm_or_decline("Commit this bounded Lightning payment?")?;
                }

                let commit = bln::commit_instruction(invoice.clone())?;
                let outcome = session
                    .commit(tag, bln::RAIL, Lock(parsed.payment_hash), &quote, commit)
                    .await?;

                let squashed = self.settle(&mut session).await?;
                Report::Paid {
                    quote,
                    outcome,
                    squashed,
                }
            }
        })
    }
}

/// Did `sync` name a url (so a failure is the command's failure)?
fn url_given(cmd: &Cmd) -> bool {
    matches!(cmd, Cmd::Sync { url: Some(_) })
}
