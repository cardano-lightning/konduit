use crate::output::{self, OutputJson};
use crate::{cardano::ADA, config::consumer::Config};
use cardano_sdk::VerificationKey;
use konduit_client::l1;
use konduit_client::l1::{Intent, OpenIntent};
use konduit_core::{Duration, Tag};
use std::{collections::BTreeMap, str};

/// Consumer tx. Can open, add, close, expire, elapse, and end.
/// Only open add and close need to be declared, the other steps are inferred from the context.
#[derive(Debug, Clone, clap::Args)]
pub struct Cmd {
    /// Open konduit channel. CSV format.
    /// Note that a MIN_ADA_BUFFER will be added to the declared amount.
    #[arg(long, value_names = ["TAG,ADAPTOR_KEY,CLOSE_PERIOD,ADA"])]
    open: Vec<OpenArgs>,

    /// Add ada to channel
    #[arg(long, value_names = ["TAG,ADA"])]
    add: Vec<TagAmount>,

    /// Close channel
    #[arg(long, value_names = ["TAG"])]
    close: Vec<Tag>,

    #[arg(long, default_value_t = false)]
    output_json: bool,
}

#[derive(Debug, Clone)]
pub struct OpenArgs {
    tag: Tag,
    sub_vkey: VerificationKey,
    close_period: Duration,
    amount: u64,
}

impl str::FromStr for OpenArgs {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let [a, b, c, d] = <[&str; 4]>::try_from(s.split(",").collect::<Vec<&str>>())
            .map_err(|_err| anyhow::anyhow!("Expected 4 args"))?;
        Ok(Self {
            tag: a.parse()?,
            sub_vkey: b.parse()?,
            close_period: c.parse()?,
            amount: d.parse::<u64>()? * ADA,
        })
    }
}

#[derive(Debug, Clone)]
struct TagAmount {
    pub tag: Tag,
    pub amount: u64,
}

impl str::FromStr for TagAmount {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let [a, b] = <[&str; 2]>::try_from(s.split(",").collect::<Vec<&str>>())
            .map_err(|_err| anyhow::anyhow!("Expected 2 args"))?;
        Ok(Self {
            tag: a.parse()?,
            amount: b.parse::<u64>()? * ADA,
        })
    }
}

impl From<TagAmount> for (Tag, Intent) {
    fn from(value: TagAmount) -> Self {
        (value.tag, Intent::Add(value.amount))
    }
}

impl From<OpenArgs> for OpenIntent {
    fn from(args: OpenArgs) -> Self {
        Self {
            tag: args.tag,
            sub_vkey: args.sub_vkey.into(),
            close_period: args.close_period,
            amount: args.amount,
        }
    }
}

impl Cmd {
    pub async fn run(self, config: &Config) -> anyhow::Result<()> {
        let connector = config.connector.connector().await?;

        let opens = self
            .open
            .into_iter()
            .map(OpenIntent::from)
            .collect::<Vec<_>>();

        let intents = self
            .add
            .iter()
            .map(|a| <(Tag, Intent)>::from(a.clone()))
            .chain(self.close.iter().map(|c| (c.clone(), Intent::Close)))
            .collect::<BTreeMap<_, _>>();

        // One connector, shared: the client reads the chain through it, and the wallet
        // submits through it. The consumer and the wallet are the one key here.
        let connector = std::sync::Arc::new(connector);
        let wallet =
            cardano_wallet::Embedded::with_key(connector.clone(), config.wallet.clone(), None);
        let client = l1::Client::new(&connector);
        let id = client
            .execute(
                &config.wallet,
                &wallet,
                None,
                opens,
                intents,
                &config.host_address,
            )
            .await?
            .txid;

        if self.output_json {
            let dto = output::TxOutput::from_id(id.to_string());
            output::render(OutputJson(true), &dto)?;
        } else {
            println!("\"{id}\"");
        }

        Ok(())
    }
}
