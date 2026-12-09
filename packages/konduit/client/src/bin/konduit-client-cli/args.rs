//! The command line, as typed requests: clap parses once, and every field holds the parsed
//! value (a [`Tag`], a [`ChannelSel`], an invoice), so a malformed one is a usage error that
//! names its flag. The selectors (`--key`, `--adaptor`, `--channel`) are one struct each,
//! flattened where a command takes them, and resolved in one place, [`crate::resolve`].

use crate::{output::Format, state};
use cardano_sdk::Hash;
use konduit_core::Tag;

#[derive(Debug, clap::Parser)]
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

    /// Skip confirmation prompts.
    #[arg(short, long, global = true)]
    pub yes: bool,

    /// How the result is written to stdout.
    #[arg(long, value_enum, default_value_t = Format::Json, global = true)]
    pub fmt: Format,
}

#[derive(Debug, clap::Subcommand)]
pub enum Cmd {
    /// The named adaptors: what each says of itself.
    Adaptor {
        #[command(subcommand)]
        cmd: AdaptorCmd,
    },
    /// Own info: the keys, by name, and the wallet's key. Touches no network.
    Info,
    /// Where everything stands: wallet, adaptors, and each of our channels.
    ///
    /// The wallet's address and balance, the named adaptors, and each of our channels (all
    /// keys) on L1 and L2, with whether its adaptor knows it and, once closed, when its next step
    /// will work (an estimate). Syncs with the chain and the adaptors first; what can't be
    /// reached is reported, not fatal (without a chain, L1 is as cached). Signs nothing.
    Status,
    /// The state files (`[state]`).
    State {
        #[command(subcommand)]
        cmd: state::StateCmd,
    },
    /// Cardano L1: the channel lifecycle on chain.
    L1 {
        #[command(subcommand)]
        cmd: L1Cmd,
    },
    /// Konduit L2: paying through a channel's adaptor.
    L2 {
        #[command(subcommand)]
        cmd: L2Cmd,
    },
}

#[derive(Debug, clap::Subcommand)]
pub enum AdaptorCmd {
    /// Ask a named adaptor (or, without one, every named adaptor) who it is, and cache the
    /// answer. Never writes the config.
    Info {
        /// An adaptor's name.
        name: Option<String>,
    },
}

/// L1: each step command queues one step on one channel, and signs and submits nothing;
/// `l1 submit` builds, signs and submits what's queued.
#[derive(Debug, clap::Subcommand)]
pub enum L1Cmd {
    /// Queue opening a channel with a named adaptor, on the terms it advertises now.
    Open {
        #[command(flatten)]
        key: KeyArg,
        /// Names the channel, with the key: hex, or text after `@` (`@demo`).
        #[arg(long, value_parser = parse_tag)]
        tag: Tag,
        #[command(flatten)]
        adaptor: AdaptorArg,
        /// Lovelace.
        amount: u64,
    },
    /// Queue adding funds to an opened channel, on top of whatever it already locks.
    Add {
        #[command(flatten)]
        channel: ChannelArg,
        /// Lovelace.
        amount: u64,
    },
    /// Queue closing an opened channel.
    Close {
        #[command(flatten)]
        channel: ChannelArg,
    },
    /// Queue taking a closed channel's funds back, once its close period is up.
    Elapse {
        #[command(flatten)]
        channel: ChannelArg,
    },
    /// Queue ending a responded channel with nothing pending: take the rest.
    End {
        #[command(flatten)]
        channel: ChannelArg,
    },
    /// Queue expiring a responded channel's timed-out pending cheques.
    Expire {
        #[command(flatten)]
        channel: ChannelArg,
    },
    /// What's queued, and the txs submitted from it not yet seen landing.
    Queue,
    /// Drop what's queued for a channel, or everything (`--all`, in-flight txs forgotten too),
    /// or forget one in-flight tx (`--txid`).
    Unqueue {
        #[command(flatten)]
        channel: ChannelArg,
        #[arg(long, conflicts_with_all = ["channel", "txid"])]
        all: bool,
        #[arg(long, value_parser = parse_txid, conflicts_with = "channel")]
        txid: Option<Hash<32>>,
    },
    /// Build, sign and submit what's queued and can go in a tx now; the rest stays queued.
    /// Asks first, unless `-y`.
    Submit,
}

#[derive(Debug, clap::Subcommand)]
pub enum L2Cmd {
    /// Squash what the channel's adaptor holds for us (sending the null squash first).
    Squash {
        #[command(flatten)]
        channel: ChannelArg,
    },
    /// Pay a payee through the adaptor's cln rail: ask the payee for an invoice, then quote,
    /// pay and squash.
    #[cfg(feature = "cln")]
    Cln {
        /// The payee's url, where the invoice is asked for.
        #[arg(long)]
        payee: String,
        /// Lovelace.
        #[arg(long)]
        amount: u64,
        #[command(flatten)]
        channel: ChannelArg,
    },
    /// Pay a BOLT11 invoice through the adaptor's bln rail: quote, pay and squash.
    #[cfg(feature = "bln")]
    Bln {
        /// The signed BOLT11 invoice.
        #[arg(long, value_parser = parse_bolt11)]
        invoice: Box<Bolt11>,
        /// The principal in lovelace, before fees.
        #[arg(long)]
        amount: u64,
        #[command(flatten)]
        channel: ChannelArg,
    },
}

/// Which signing key: by name, under `[keys]`. Default: the only key.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct KeyArg {
    #[arg(long)]
    pub key: Option<String>,
}

/// Which adaptor: by name, under `[adaptors]`. Default: the only adaptor.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct AdaptorArg {
    #[arg(long)]
    pub adaptor: Option<String>,
}

/// Which of our channels. Default: the only open one.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct ChannelArg {
    /// Its tag (hex, or text after `@`), or its whole keytag (hex).
    #[arg(long, value_name = "TAG|KEYTAG", value_parser = parse_channel)]
    pub channel: Option<ChannelSel>,
}

/// How `--channel` names a channel: bytes that are its tag, or its keytag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelSel(pub Vec<u8>);

impl ChannelSel {
    pub fn matches(&self, keytag: &konduit_core::Keytag) -> bool {
        keytag.split().1.as_ref() == self.0.as_slice() || keytag.as_ref() == self.0.as_slice()
    }
}

/// A tag as `--tag` takes it: hex, or text after `@`.
pub fn parse_tag(s: &str) -> Result<Tag, String> {
    konduit_config::bytes::parse(s)
        .map(Tag::from)
        .map_err(|e| e.to_string())
}

fn parse_channel(s: &str) -> Result<ChannelSel, String> {
    konduit_config::bytes::parse(s)
        .map(ChannelSel)
        .map_err(|e| e.to_string())
}

/// A BOLT11 invoice: as given, and parsed.
#[cfg(feature = "bln")]
#[derive(Debug, Clone)]
pub struct Bolt11 {
    pub text: String,
    pub parsed: bln_sdk::types::Invoice,
}

#[cfg(feature = "bln")]
fn parse_bolt11(s: &str) -> Result<Box<Bolt11>, String> {
    use std::str::FromStr;
    let parsed =
        bln_sdk::types::Invoice::from_str(s).map_err(|e| format!("not a BOLT11 invoice: {e:?}"))?;
    Ok(Box::new(Bolt11 {
        text: s.to_string(),
        parsed,
    }))
}

fn parse_txid(s: &str) -> Result<Hash<32>, String> {
    let bytes: [u8; 32] = hex::decode(s)
        .map_err(|e| e.to_string())?
        .try_into()
        .map_err(|_| "a txid is 32 bytes of hex".to_string())?;
    Ok(Hash::from(bytes))
}
