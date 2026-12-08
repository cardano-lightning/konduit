//! A consumer's session: the stateful instance over what it keeps.
//!
//! Fat context, thin methods. The session holds everything an operation
//! needs — the config, the cache, the cheque book, the signing key, the chain
//! connector, the live adaptor clients — so each method is little more than
//! "look up the right client, check, act, record":
//!
//! - [`l1::Client`] and [`l2::Client`] stay as they are: stateless, and usable
//!   on their own. The session wraps them.
//! - Three things are kept. The cheque book, by its [`BookKeeper`], is the one that
//!   matters: its changes are handed to an `on_change` *before* they are applied, so a
//!   platform can append each durably, and if that fails the operation fails. The
//!   [`Config`] (the adaptors we know) and the [`Cache`] (what we've learned, and activity
//!   logs) are conveniences: mutated directly, and saved by the caller whenever it
//!   likes ([`Session::config`], [`Session::cache`]).
//! - An adaptor is its url. [`Session::sync_info`] asks it who it is;
//!   [`Session::sync_l1`] scans the chain for our channels and matches each to
//!   the known adaptor with its key. Where that isn't exactly one, the caller
//!   is told, and chooses with [`Session::select`].
//! - Channels are addressed by [`Keytag`] (our key, and the channel's tag), so one session
//!   can serve several keys. Which keys are ours is the [`Keyring`], and a scan of the chain
//!   keeps only channels of those.
//!
//! The keyring and the wallet are constructor arguments, and their keys are never recorded.

use crate::{
    Adaptor,
    book_keeper::BookKeeper,
    cache::{Cache, ChannelEntry, Info, L1Entry, L1Event, L2Entry, L2Event, Resolution},
    config::Config,
    core::{Address, Credential, Duration, Hash, Keytag, Lock, SquashBody, Tag, address::kind},
    keyring::Keyring,
    l1::{self, Intent, OpenIntent},
    l2,
    signer::Signer,
};
use anyhow::{Result, anyhow, bail};
use cardano_connector::CardanoConnector;
use cardano_wallet::Wallet;
use http_client::{Transport, codec};
use konduit_core::VerifyingKey;
use konduit_l2_dto::{commit, info, quote, squash};
use konduit_tx2::Queue;
use std::collections::{BTreeMap, BTreeSet};

/// How to reach an adaptor, given its url.
type Http<T> = Box<dyn Fn(&str) -> http_client::Client<T, codec::Json>>;

/// What [`Session::sync_l1`] made of one channel.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct ChannelStatus {
    pub keytag: Keytag,
    pub tag: Tag,
    /// The adaptor the channel is with, by key, as the chain says.
    pub adaptor_key: VerifyingKey,
    pub stage: String,
    pub amount: u64,
    /// Which known adaptor serves it. Not settled if ambiguous, or missing.
    pub resolution: Resolution,
}

/// The outcome of [`Session::sync_l1`].
#[derive(Debug, Clone, Default)]
pub struct L1Sync {
    pub channels: Vec<ChannelStatus>,
    /// Known adaptors that couldn't be reached to learn their key, and why. A channel
    /// of theirs would show as missing, or ambiguous, for want of them.
    pub unreachable: Vec<(String, String)>,
}

pub struct Session<C: CardanoConnector, T: Transport, W: Wallet> {
    /// Only a convenience: mutated directly, and saved by the caller whenever it likes.
    config: Config,
    /// Only a convenience: mutated directly, and saved by the caller whenever it likes.
    cache: Cache,
    /// The cheques we've signed, kept by its own guard.
    book: BookKeeper,
    /// The keys we sign with, and so which channels are ours: held, never recorded.
    keyring: Keyring,
    /// Who pays for transactions: fuel, collateral, change, submission. Not the keyring:
    /// the key that owns a channel need not be the one that pays for stepping it.
    wallet: W,
    connector: C,
    http: Http<T>,
    /// Where the konduit validator is deployed, if it's been said. Otherwise
    /// the adaptor's `/info` is asked.
    host_address: Option<Address<kind::Shelley>>,
    stake_credential: Option<Credential>,
    /// Live clients, by url, for adaptors we've talked to this run.
    adaptors: Vec<(String, Adaptor<T>)>,
    l1_tuning: l1::Tuning,
}

impl<C, T, W> Session<C, T, W>
where
    C: CardanoConnector,
    T: Transport,
    T::Error: Into<anyhow::Error>,
    W: Wallet,
{
    pub fn new(
        config: Config,
        cache: Cache,
        book: BookKeeper,
        keyring: Keyring,
        wallet: W,
        connector: C,
        http: impl Fn(&str) -> http_client::Client<T, codec::Json> + 'static,
    ) -> Self {
        Self {
            config,
            cache,
            book,
            keyring,
            wallet,
            connector,
            http: Box::new(http),
            host_address: None,
            stake_credential: None,
            adaptors: Vec::new(),
            l1_tuning: l1::Tuning::default(),
        }
    }

    /// How L1 txs are made. Default: [`l1::Tuning::default`].
    pub fn set_l1_tuning(&mut self, tuning: l1::Tuning) {
        self.l1_tuning = tuning;
    }

    pub fn l1_tuning(&self) -> &l1::Tuning {
        &self.l1_tuning
    }

    /// Where the konduit validator is deployed. If never said, an adaptor's `/info` is asked.
    pub fn set_host_address(&mut self, host_address: Address<kind::Shelley>) {
        self.host_address = Some(host_address);
    }

    pub fn with_stake_credential(mut self, stake_credential: Option<Credential>) -> Self {
        self.stake_credential = stake_credential;
        self
    }

    pub fn keyring(&self) -> &Keyring {
        &self.keyring
    }

    /// Add and remove keys here.
    pub fn keyring_mut(&mut self) -> &mut Keyring {
        &mut self.keyring
    }

    pub fn book(&self) -> &BookKeeper {
        &self.book
    }

    // ---- config ---------------------------------------------------------

    /// The adaptors we know: [`Config::urls`] for all, [`Config::get`] for one.
    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn add_adaptor(&mut self, url: &str) -> Result<()> {
        let url = Config::normalize(url);
        if url.is_empty() {
            bail!("an adaptor needs a url");
        }
        self.config.add(&url);
        Ok(())
    }

    /// Forgets an adaptor, and everything cached of it, including any channel's choice of it.
    pub fn del_adaptor(&mut self, url: &str) -> Result<()> {
        let url = Config::normalize(url);
        self.config.del(&url);
        self.adaptors.retain(|(u, _)| *u != url);
        self.cache.forget(&url);
        Ok(())
    }

    // ---- cache ----------------------------------------------------------

    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    /// Drops log entries older than `before`; returns how many went.
    pub fn gc_cache(&mut self, before: Duration) -> usize {
        self.cache.gc(before)
    }

    /// Asks the adaptor at `url` (which must be in the config) who it is and on what terms,
    /// and remembers the answer.
    pub async fn sync_info(&mut self, url: &str) -> Result<info::Response> {
        let url = Config::normalize(url);
        if !self.config.contains(&url) {
            bail!("{url} is not a known adaptor; add it first");
        }
        let adaptor = Adaptor::new((self.http)(&url), None).await?;
        let info = adaptor.info().clone();

        self.cache.insert_info(
            &url,
            Info {
                fetched_at: l2::now(),
                response: info.clone(),
            },
        );
        log_l2(&mut self.cache, L2Event::Info { url: url.clone() });

        self.adaptors.retain(|(u, _)| *u != url);
        self.adaptors.push((url, adaptor));
        Ok(info)
    }

    /// Chooses which adaptor serves the channel `keytag`. The adaptor must be known, its info
    /// cached, and, if the channel has been seen on chain, hold the key the chain names.
    pub fn select(&mut self, keytag: &Keytag, url: &str) -> Result<()> {
        let url = Config::normalize(url);
        if !self.config.contains(&url) {
            bail!("{url} is not a known adaptor; add it first");
        }
        let key = self
            .cache
            .info(&url)
            .ok_or_else(|| anyhow!("nothing is known of {url} yet; sync its info first"))?
            .adaptor_key();

        let keytag = keytag.clone();
        let mut entry = match self.cache.channel(&keytag) {
            Some(known) if known.adaptor_key != key => bail!(
                "channel {keytag} is with adaptor {:?}, but {url} says it is {key:?}",
                known.adaptor_key
            ),
            Some(known) => known.clone(),
            None => ChannelEntry {
                adaptor_key: key,
                stage: "unseen".into(),
                amount: 0,
                seen_at: l2::now(),
                adaptor: None,
            },
        };
        entry.adaptor = Some(url);
        self.cache.insert_channel(keytag, entry);
        Ok(())
    }

    // ---- l1 -------------------------------------------------------------

    fn l1(&self) -> l1::Client<'_, C> {
        l1::Client::with_tuning(&self.connector, self.l1_tuning.clone())
    }

    /// Scans the chain for our channels (those of any key on the keyring), and matches each to
    /// the known adaptor with its key.
    ///
    /// Adaptors we've never heard from are asked first (those already cached are not: use
    /// [`Self::sync_info`] to refresh). A channel is settled if exactly one known adaptor
    /// has its key, or several do and an earlier choice is still among them. Otherwise it
    /// comes back ambiguous or missing, for the caller to put to the user.
    pub async fn sync_l1(&mut self) -> Result<L1Sync> {
        if self.keyring.is_empty() {
            bail!("the keyring is empty, so no channel is ours to look for");
        }

        let mut unreachable = Vec::new();
        for url in self.config.urls().to_vec() {
            if self.cache.info(&url).is_none()
                && let Err(e) = self.sync_info(&url).await
            {
                unreachable.push((url, format!("{e:#}")));
            }
        }

        let keyring = &self.keyring;
        let channels: Vec<_> = self
            .l1()
            .channels(|key| keyring.has(key), self.stake_credential.as_ref())
            .await?
            .collect();

        let now = l2::now();
        let mut seen = BTreeSet::new();
        let mut statuses = Vec::new();
        for (_out_ref, channel) in channels {
            let keytag = channel.keytag();
            let adaptor_key = channel.constants().sub_vkey;
            let stage = channel.stage().label().to_string();
            let amount = channel.amount();

            let prior = self.cache.channel(&keytag).cloned();
            let resolution = self.cache.resolve(&self.config, &keytag, &adaptor_key);

            if prior
                .as_ref()
                .is_none_or(|p| p.stage != stage || p.amount != amount)
            {
                log_l1(
                    &mut self.cache,
                    L1Event::Observed {
                        keytag: keytag.clone(),
                        stage: stage.clone(),
                        amount,
                    },
                );
            }
            self.cache.insert_channel(
                keytag.clone(),
                ChannelEntry {
                    adaptor_key,
                    stage: stage.clone(),
                    amount,
                    seen_at: now,
                    adaptor: resolution.adaptor().map(str::to_string),
                },
            );

            seen.insert(keytag.clone());
            statuses.push(ChannelStatus {
                keytag,
                tag: channel.constants().tag.clone(),
                adaptor_key,
                stage,
                amount,
                resolution,
            });
        }

        // What the chain no longer shows is no longer a channel.
        let gone: Vec<Keytag> = self
            .cache
            .channels()
            .map(|(k, _)| k.clone())
            .filter(|k| !seen.contains(k))
            .collect();
        for keytag in gone {
            self.cache.remove_channel(&keytag);
        }

        Ok(L1Sync {
            channels: statuses,
            unreachable,
        })
    }

    /// Where the validator is deployed: as said, else as the adaptor at `url` (or any we've
    /// heard from) says.
    fn host_address_for(&self, url: Option<&str>) -> Result<Address<kind::Shelley>> {
        if let Some(address) = &self.host_address {
            return Ok(address.clone());
        }
        let cached = match url {
            Some(url) => self.cache.info(url),
            None => self.cache.infos().next().map(|(_, c)| c),
        }
        .ok_or_else(|| anyhow!("no host address: where is the validator deployed? sync an adaptor's info, or give it"))?;
        Address::try_from(cached.response.tx_help.host_address.as_str())
    }

    /// Opens the channel `keytag` (so, with its key) with the adaptor at `url`, on the terms
    /// it states now.
    ///
    /// The terms are asked afresh, whatever is cached: they are fixed on chain.
    pub async fn open(&mut self, url: &str, keytag: &Keytag, amount: u64) -> Result<Hash<32>> {
        let (key, tag) = keytag.split();
        let url = Config::normalize(url);
        let info = self.sync_info(&url).await?;
        let params = &info.channel_parameters;
        let open = OpenIntent {
            tag,
            sub_vkey: params.adaptor_key,
            close_period: params.close_period,
            amount,
        };

        let tx = self
            .execute("open", Some(&url), &key, vec![open], BTreeMap::new())
            .await?;
        // It will be on chain: remember who serves it, until a scan shows it.
        self.select(keytag, &url)?;
        Ok(tx)
    }

    /// Adds funds to the channel.
    pub async fn add(&mut self, keytag: &Keytag, amount: u64) -> Result<Hash<32>> {
        let (key, tag) = keytag.split();
        let url = self.url_of(keytag)?;
        let host_address = self.host_address_for(Some(&url))?;
        let signer = self.keyring.signer(&key)?;
        let tx = self
            .l1()
            .add(
                &signer,
                &self.wallet,
                self.stake_credential.as_ref(),
                &tag,
                amount,
                &host_address,
            )
            .await?;
        log_l1(
            &mut self.cache,
            L1Event::Submitted {
                kind: "add".to_string(),
                tx: tx.to_string(),
            },
        );
        Ok(tx)
    }

    /// Closes the channel.
    pub async fn close(&mut self, keytag: &Keytag) -> Result<Hash<32>> {
        let (key, tag) = keytag.split();
        let url = self.url_of(keytag)?;
        self.execute(
            "close",
            Some(&url),
            &key,
            vec![],
            BTreeMap::from([(tag, Intent::Close)]),
        )
        .await
    }

    /// Steps `key`'s channels on, settling whatever the chain already allows.
    pub async fn step(&mut self, key: &VerifyingKey) -> Result<Hash<32>> {
        self.execute("step", None, key, vec![], BTreeMap::new())
            .await
    }

    /// A queue over every channel one of our keys is party to, as consumer or adaptor, paid
    /// for by the wallet. What can be staged on each follows from which of its keys we hold
    /// (see [`konduit_tx2::Channel::can`]). Stage on it, pick, then [`Session::submit`].
    ///
    /// The validator is looked for at the host address, or at `url`'s if none is set.
    pub async fn stage(&self, url: Option<&str>) -> Result<Queue> {
        let host_address = self.host_address_for(url)?;
        let mut queue = self
            .l1()
            .queue(&self.wallet, self.stake_credential.as_ref(), &host_address)
            .await?;
        let keyring = &self.keyring;
        queue.keep_if(|channel| {
            let constants = channel.constants();
            keyring.has(&constants.add_vkey) || keyring.has(&constants.sub_vkey)
        });
        Ok(queue)
    }

    /// Builds what `queue` has picked, signs with the wallet and every keyring key it needs,
    /// and submits through the wallet. Fails, submitting nothing, if a key that must sign is
    /// not on the keyring.
    pub async fn submit(&mut self, mut queue: Queue) -> Result<Hash<32>> {
        let signers = queue.picked_signers();
        let (mut tx, wallet_vk) = self.l1().build(&mut queue, &self.wallet).await?;
        for signer in signers.into_iter().filter(|s| s != &wallet_vk) {
            let key = VerifyingKey::from(signer);
            let signature = self.keyring.sign(&key, tx.id().as_ref()).await?;
            tx.add_witness(signer, cardano_sdk::Signature::from(signature));
        }
        let id = self.wallet.submit(&tx).await?;
        log_l1(
            &mut self.cache,
            L1Event::Submitted {
                kind: "tx".to_string(),
                tx: id.to_string(),
            },
        );
        Ok(id)
    }

    /// Submits a transaction whose channels are `key`'s, paid for by the wallet.
    async fn execute(
        &mut self,
        kind: &str,
        url: Option<&str>,
        key: &VerifyingKey,
        opens: Vec<OpenIntent>,
        intents: BTreeMap<Tag, Intent>,
    ) -> Result<Hash<32>> {
        let host_address = self.host_address_for(url)?;
        let signer = self.keyring.signer(key)?;
        let tx = self
            .l1()
            .execute(
                &signer,
                &self.wallet,
                self.stake_credential.as_ref(),
                opens,
                intents,
                &host_address,
            )
            .await?;
        log_l1(
            &mut self.cache,
            L1Event::Submitted {
                kind: kind.to_string(),
                tx: tx.to_string(),
            },
        );
        Ok(tx)
    }

    // ---- l2 -------------------------------------------------------------

    /// The url of the adaptor chosen to serve `keytag`.
    fn url_of(&self, keytag: &Keytag) -> Result<String> {
        match self.cache.channel(keytag) {
            None => {
                bail!("channel {keytag} is not known; sync with the chain, or select its adaptor")
            }
            Some(entry) => {
                let url = entry.adaptor.clone().ok_or_else(|| {
                    anyhow!("no adaptor is chosen for channel {keytag}; select one")
                })?;
                // A choice of an adaptor we no longer know is no choice.
                if !self.config.contains(&url) {
                    bail!(
                        "channel {keytag} was served by {url}, which is no longer known; select an adaptor"
                    );
                }
                Ok(url)
            }
        }
    }

    /// The adaptor serving `keytag`, connected.
    async fn serving(&mut self, keytag: &Keytag) -> Result<String> {
        let url = self.url_of(keytag)?;
        if !self.adaptors.iter().any(|(u, _)| *u == url) {
            self.sync_info(&url).await?;
        }
        Ok(url)
    }

    pub async fn quote(
        &mut self,
        keytag: &Keytag,
        rail: &str,
        amount: u64,
        instruction: Vec<u8>,
    ) -> Result<quote::Response> {
        let url = self.serving(keytag).await?;
        let signer = self.keyring.signer(&keytag.split().0)?;
        let quoted = l2_for(&mut self.adaptors, &signer, &url, keytag)?
            .quote(rail, amount, instruction)
            .await?;
        log_l2(
            &mut self.cache,
            L2Event::Quote {
                keytag: keytag.clone(),
                rail: rail.to_string(),
                amount,
                fee: quoted.fee,
            },
        );
        Ok(quoted)
    }

    /// Commits `quote`. Refused if `lock` was already signed for another cheque; the same
    /// cheque may be signed again. The stub is on record before the cheque leaves.
    pub async fn commit(
        &mut self,
        keytag: &Keytag,
        rail: &str,
        lock: Lock,
        quote: &quote::Response,
        instruction: Vec<u8>,
    ) -> Result<commit::Response> {
        let url = self.serving(keytag).await?;
        let signer = self.keyring.signer(&keytag.split().0)?;
        let outcome = l2_for(&mut self.adaptors, &signer, &url, keytag)?
            .commit(&mut self.book, rail, lock, quote, instruction)
            .await?;
        log_l2(
            &mut self.cache,
            L2Event::Commit {
                keytag: keytag.clone(),
                rail: rail.to_string(),
                lock,
                amount: quote.amount,
            },
        );
        Ok(outcome)
    }

    /// Where the inbound leg stands: what the adaptor expects signed next, and
    /// the unlocked cheques a pending payment has resolved into.
    pub async fn squash_status(&mut self, keytag: &Keytag) -> Result<squash::Response> {
        let url = self.serving(keytag).await?;
        let signer = self.keyring.signer(&keytag.split().0)?;
        l2_for(&mut self.adaptors, &signer, &url, keytag)?
            .squash_status()
            .await
    }

    /// Signs and offers a squash.
    pub async fn squash(&mut self, keytag: &Keytag, body: SquashBody) -> Result<squash::Response> {
        let url = self.serving(keytag).await?;
        let signer = self.keyring.signer(&keytag.split().0)?;
        l2_for(&mut self.adaptors, &signer, &url, keytag)?
            .squash(body)
            .await
    }

    /// Acts on an adaptor's squash `status`. With `and_confirm`, squashes what it
    /// proposes, accepting only unlocked cheques the book shows we signed.
    /// Returns the locks squashed.
    pub async fn apply_squash(
        &mut self,
        keytag: &Keytag,
        status: squash::Response,
        and_confirm: bool,
    ) -> Result<Vec<Lock>> {
        self.book.gc(l2::now())?;

        let url = self.serving(keytag).await?;
        let signer = self.keyring.signer(&keytag.split().0)?;
        let squashed = l2_for(&mut self.adaptors, &signer, &url, keytag)?
            .sync(status, and_confirm, &self.book)
            .await?;
        log_l2(
            &mut self.cache,
            L2Event::Squash {
                keytag: keytag.clone(),
                squashed: squashed.len() as u64,
            },
        );
        Ok(squashed)
    }

    /// Squashes what the adaptor owes us now, unprompted.
    pub async fn sync(&mut self, keytag: &Keytag) -> Result<Vec<Lock>> {
        let status = self.squash(keytag, SquashBody::default()).await?;
        self.apply_squash(keytag, status, true).await
    }
}

fn log_l1(cache: &mut Cache, event: L1Event) {
    cache.push_l1(L1Entry {
        at: l2::now(),
        event,
    });
}

fn log_l2(cache: &mut Cache, event: L2Event) {
    cache.push_l2(L2Entry {
        at: l2::now(),
        event,
    });
}

/// The l2 client for the channel `keytag`: the adaptor at `url`, speaking as that
/// channel. (An adaptor client speaks as one channel at a time, so this points it
/// at the right one first.)
fn l2_for<'a, T, S>(
    adaptors: &'a mut [(String, Adaptor<T>)],
    signer: &'a S,
    url: &str,
    keytag: &Keytag,
) -> Result<l2::Client<'a, T, S>>
where
    T: Transport,
    T::Error: Into<anyhow::Error>,
    S: Signer,
{
    let adaptor = adaptors
        .iter_mut()
        .find(|(u, _)| u == url)
        .map(|(_, a)| a)
        .ok_or_else(|| anyhow!("adaptor {url} is not connected"))?;
    adaptor.set_keytag(Some(keytag));
    Ok(l2::Client::new(adaptor, signer))
}
