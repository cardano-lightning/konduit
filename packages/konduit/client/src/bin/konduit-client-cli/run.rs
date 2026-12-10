//! Each command, run: one handler per endpoint, taking its typed request and returning its
//! typed output, or a typed [`Error`]. Nothing here writes stdout; stderr only through
//! [`prompt`].

use crate::{
    args::{AdaptorCmd, ChannelSel, Cmd, L1Cmd, L2Cmd},
    config::Config,
    connector,
    errors::{self, Cause, Error},
    output::{self, AdaptorInfo, Info, Infos, Output, Pruned, Squashed},
    prompt::Prompt,
    state::StateCmd,
};
use anyhow::anyhow;
use cardano_sdk::{Address, Credential, Hash, NetworkId, SigningKey, address::kind::Shelley};
use cardano_wallet::Embedded;
use http_client::transport;
use konduit_client::{
    ctx::Unqueue,
    keyring::Keyring,
    l1::{Intent, StageError},
    policy::Consent,
    resolve,
    view::tag_label,
};
use konduit_core::{Duration, Keytag};
use konduit_tx2::step::Can;
use std::{collections::BTreeMap, sync::Arc};

pub type Chain = cardano_connector_any::Connector;
pub type Reqwest = transport::Reqwest;
/// What every command but `info` and `state dump` runs on.
pub type Ctx = konduit_client::Ctx<Arc<Chain>, Embedded<Chain>, Reqwest, Prompt>;

pub fn client_json(base_url: String) -> http_client::Client<Reqwest, http_client::codec::Json> {
    let transport = transport::Reqwest::new(Some(web_time::Duration::from_secs(10)));
    http_client::Client::new(transport, http_client::codec::Json, base_url)
}

/// What a command runs under that the lib's [`Ctx`] doesn't hold: how to reach the chain, and
/// the key of the wallet that pays through it.
pub struct Run {
    wallet_key: SigningKey,
    cardano: Option<connector::Config>,
}

fn now_ms() -> u64 {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .expect("time since the epoch")
        .as_millis() as u64
}

/// What a failure says, without who said it (the key it is listed under names them).
fn why(e: &Error) -> String {
    match e {
        Error::Adaptor { error, .. } => error.to_string(),
        e => e.to_string(),
    }
}

impl Run {
    /// The config, split: what the CLI keeps, and the lib's [`konduit_client::config::Config`].
    /// `yes` (`-y`) makes squashes automatic for the run; the [`Prompt`] answers the rest.
    pub fn new(yes: bool, config: Config) -> (Self, konduit_client::config::Config) {
        let mut keyring = Keyring::new();
        for (name, key) in &config.keys {
            keyring.add_named(name, key.clone());
        }
        let mut parts = konduit_client::config::Config::new(config.adaptor_urls(), keyring);
        parts.l1_tuning = config.l1_tuning();
        parts.host_address = config.ref_script_host;
        parts.policy = config.policy;
        if yes {
            parts.policy.squash = Consent::Auto;
        }
        let run = Self {
            wallet_key: config.wallet_key,
            cardano: config.cardano,
        };
        (run, parts)
    }

    pub async fn cmd(&self, ctx: &mut Ctx, cmd: &Cmd) -> errors::Result<Output> {
        match cmd {
            Cmd::Info
            | Cmd::State {
                cmd: StateCmd::Dump { .. },
            } => unreachable!("run without the state, in main"),
            Cmd::Status => {
                let chain_error = self.connect(ctx).await.err().map(|e| Cause(e).to_string());
                out(ctx.status(chain_error).await)
            }
            Cmd::Adaptor {
                cmd: AdaptorCmd::Info { name },
            } => out(adaptor_info(ctx, name.as_deref()).await?),
            Cmd::State {
                cmd: StateCmd::Prune { older_than_days },
            } => out(prune(ctx, *older_than_days)),
            Cmd::L1 { cmd } => self.l1(ctx, cmd).await,
            Cmd::L2 { cmd } => self.l2(ctx, cmd).await,
        }
    }

    /// Reaches the chain by `[cardano]`, unless it already is: the chain, and the wallet that
    /// pays through it.
    async fn connect(&self, ctx: &mut Ctx) -> anyhow::Result<()> {
        if ctx.io.chain.is_some() {
            return Ok(());
        }
        let cardano = self
            .cardano
            .as_ref()
            .ok_or_else(|| anyhow!("no `cardano` table in the config"))?;
        let chain = Arc::new(cardano.connect().await?);
        ctx.io.wallet = Some(Embedded::with_key(
            chain.clone(),
            self.wallet_key.clone(),
            None,
        ));
        ctx.io.chain = Some(chain);
        Ok(())
    }

    // ---- offline ----------------------------------------------------------

    /// The wallet's address, on the network `[cardano]` names (none without it).
    fn wallet_address(&self) -> Option<Address<Shelley>> {
        let network = self.cardano.as_ref()?.network()?;
        let vk = self.wallet_key.to_verification_key();
        Some(Address::new(
            NetworkId::from(network),
            Credential::from_key(Hash::<28>::new(vk)),
        ))
    }

    /// `info`: our keys, by name, and the wallet's.
    pub fn info(&self, config: &konduit_client::config::Config) -> Info {
        Info {
            keys: config
                .keyring
                .named()
                .into_iter()
                .map(|(name, key)| (name, key.to_string()))
                .collect(),
            wallet_key: self.wallet_key.to_verification_key().to_string(),
            wallet_address: self.wallet_address().map(|a| a.to_string()),
        }
    }

    // ---- L1 ---------------------------------------------------------------

    async fn l1(&self, ctx: &mut Ctx, cmd: &L1Cmd) -> errors::Result<Output> {
        // A choice that can't be made fails before the chain is dialled.
        if let L1Cmd::Open { key, adaptor, .. } = cmd {
            ctx.config.key(key.key.as_deref())?;
            ctx.config.adaptor(adaptor.adaptor.as_deref())?;
        }
        // Dropping from the queue reads no chain.
        if let L1Cmd::Unqueue { channel, all, txid } = cmd {
            let which = match (all, txid) {
                (true, _) => Unqueue::All,
                (false, Some(txid)) => Unqueue::Tx(*txid),
                (false, None) => Unqueue::Channel(ctx.queued(channel.channel.as_ref())?),
            };
            return out(ctx.unqueue(which)?);
        }
        self.connect(ctx).await.map_err(Error::chain)?;
        let (channel, intent) = match cmd {
            L1Cmd::Open {
                key,
                tag,
                adaptor,
                amount,
            } => {
                let (_, key) = ctx.config.key(key.key.as_deref())?;
                let (name, _) = ctx.config.adaptor(adaptor.adaptor.as_deref())?;
                let keytag = Keytag::new(&key, tag);
                let queued = ctx
                    .queue_open(&name, &keytag, *amount)
                    .await
                    .map_err(|e| Error::lib(e, Some(&name), Some(&tag_label(tag))))?;
                return out(output::Queued { queued });
            }
            L1Cmd::Add { channel, amount } => (channel, Intent::Add(*amount)),
            L1Cmd::Close { channel } => (channel, Intent::Close),
            L1Cmd::Elapse { channel } => (channel, Intent::Elapse),
            L1Cmd::End { channel } => (channel, Intent::End),
            L1Cmd::Expire { channel } => (channel, Intent::Expire),
            L1Cmd::Queue => return out(ctx.sync_queue().await.map_err(Error::chain)?),
            L1Cmd::Submit => return out(ctx.submit().await?),
            L1Cmd::Unqueue { .. } => unreachable!("run above, offline"),
        };
        let keytag = channel_l1(ctx, channel.channel.as_ref()).await?;
        let queued = ctx
            .queue_step(&keytag, intent)
            .await
            .map_err(|e| step_error(ctx, e))?;
        out(output::Queued { queued })
    }

    // ---- L2 ---------------------------------------------------------------

    /// An L2 command: on the cache, unless it shows no channel `--channel` names and a chain is
    /// configured; then the chain is reached, and the channel resolved as L1 commands do.
    async fn l2(&self, ctx: &mut Ctx, cmd: &L2Cmd) -> errors::Result<Output> {
        let given = match cmd {
            L2Cmd::Squash { channel } => channel,
            #[cfg(feature = "cln")]
            L2Cmd::Cln { channel, .. } => channel,
            #[cfg(feature = "bln")]
            L2Cmd::Bln { channel, .. } => channel,
        };
        let given = given.channel.as_ref();
        let keytag = match ctx.channel(given) {
            Err(resolve::Error::NoChannel { .. }) if self.cardano.is_some() => {
                self.connect(ctx).await.map_err(Error::chain)?;
                channel_l1(ctx, given).await?
            }
            keytag => keytag?,
        };
        l2_on(ctx, keytag, cmd).await
    }
}

/// The channel `given` names among ours; if the cache shows none, the chain is asked first.
async fn channel_l1(ctx: &mut Ctx, given: Option<&ChannelSel>) -> errors::Result<Keytag> {
    match ctx.channel(given) {
        Err(resolve::Error::NoChannel { .. }) => {
            ctx.sync_l1().await.map_err(Error::chain)?;
            Ok(ctx.channel(given)?)
        }
        other => Ok(other?),
    }
}

/// `adaptor info`: the one named, or every named adaptor, asked afresh and cached. One named
/// that fails is an error; of several, those that fail are listed, unless all do.
async fn adaptor_info(ctx: &mut Ctx, given: Option<&str>) -> errors::Result<Infos> {
    let named: Vec<(String, String)> = match given {
        Some(given) => vec![ctx.config.adaptor(Some(given))?],
        None => ctx.config.adaptors.clone().into_iter().collect(),
    };
    let mut infos = Infos {
        adaptors: BTreeMap::new(),
        unreachable: BTreeMap::new(),
    };
    for (name, url) in named {
        match ctx.sync_info(&name).await {
            Ok(info) => {
                infos.adaptors.insert(name, AdaptorInfo { url, info });
            }
            Err(e) => {
                let e = Error::lib(e, Some(&name), None);
                if given.is_some() {
                    return Err(e);
                }
                infos.unreachable.insert(name, why(&e));
            }
        }
    }
    if infos.adaptors.is_empty() && !infos.unreachable.is_empty() {
        let all: Vec<String> = infos
            .unreachable
            .iter()
            .map(|(name, why)| format!("{name}: {why}"))
            .collect();
        return Err(anyhow!("no adaptor answered ({})", all.join("; ")).into());
    }
    Ok(infos)
}

async fn l2_on(ctx: &mut Ctx, keytag: Keytag, cmd: &L2Cmd) -> errors::Result<Output> {
    let on = On {
        adaptor: ctx.serving(&keytag).await?,
        tag: ctx.channel_ref(&keytag).tag,
    };
    let payment = match cmd {
        L2Cmd::Squash { .. } => {
            let squash = ctx.squash(&keytag).await.map_err(|e| on.fail(e))?;
            return out(Squashed {
                squash,
                channel: ctx.channel_ref(&keytag),
            });
        }

        #[cfg(feature = "cln")]
        L2Cmd::Cln { payee, amount, .. } => {
            use konduit_client::rail::cln;
            // The invoice comes from the payee, not from the adaptor.
            let invoice = cln::request_invoice(&client_json(payee.clone()), *amount)
                .await
                .map_err(|e| Error::Payee {
                    url: payee.clone(),
                    cause: Cause(e),
                })?;
            cln::payment(payee, &invoice)?
        }

        #[cfg(feature = "bln")]
        L2Cmd::Bln {
            invoice, amount, ..
        } => konduit_client::rail::bln::payment(&invoice.text, &invoice.parsed, *amount)?,
    };
    out(ctx.pay(&keytag, payment).await.map_err(|e| on.fail(e))?)
}

/// One thing a channel can do, as an error lists it: `elapse after <when>`, or the step.
fn can_text(can: &Can, now_ms: u64) -> String {
    let (step, after) = match can {
        Can::Add => ("add", None),
        Can::Close => ("close", None),
        Can::Elapse { after } => ("elapse", Some(after)),
        Can::Expire { after } => ("expire", Some(after)),
        Can::End { after } => ("end", after.as_ref()),
        other => return format!("{other:?}").to_lowercase(),
    };
    match after {
        Some(t) => format!("{step} after {}", output::when(u64::from(*t), now_ms)),
        None => step.into(),
    }
}

/// How an L2 command's failures are named: by the channel's adaptor and tag.
struct On {
    adaptor: String,
    tag: String,
}

impl On {
    /// A library failure: the adaptor's, if it was the adaptor's, else as it came.
    fn fail(&self, e: anyhow::Error) -> Error {
        Error::lib(e, Some(&self.adaptor), Some(&self.tag))
    }
}

/// A command's typed result, ready to render.
fn out(value: impl serde::Serialize) -> errors::Result<Output> {
    Ok(Output::of(value)?)
}

/// `state prune`: drops history older than `older_than_days`.
fn prune(ctx: &mut Ctx, older_than_days: u64) -> Pruned {
    let before = Duration::from_millis(now_ms())
        .saturating_sub(Duration::from_secs(older_than_days * 24 * 60 * 60));
    Pruned {
        dropped: ctx.state.history.prune(before),
    }
}

/// A failure to queue a step: the channel's, typed, if its stage can't take it.
fn step_error(ctx: &Ctx, e: anyhow::Error) -> Error {
    match e.downcast_ref::<StageError>() {
        Some(StageError::Refused {
            keytag,
            intent,
            stage,
            can,
        }) => {
            let now = now_ms();
            Error::Step {
                tag: ctx.channel_ref(keytag).tag,
                step: intent.label(),
                stage: stage.clone(),
                can: can.iter().map(|c| can_text(c, now)).collect(),
            }
        }
        _ => Error::from(e),
    }
}
