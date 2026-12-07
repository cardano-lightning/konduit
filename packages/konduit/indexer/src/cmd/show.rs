use cardano_sdk::VerificationKey;
use konduit_core::Tag;
use konduit_indexer::{SqliteStore, Store};

use super::config::Config;
use crate::OutputFormat;

#[derive(Debug, clap::Args)]
pub struct Args {
    #[arg(long)]
    pub add_vkey: VerificationKey,

    #[arg(long)]
    pub tag: Tag,

    #[arg(long, default_value = "text", value_enum)]
    pub output_format: OutputFormat,
}

pub fn run(config: Config, args: Args) -> anyhow::Result<()> {
    let conn = rusqlite::Connection::open(&config.db.path)?;
    let mut store = SqliteStore::new(conn)?;
    let channel_ids = store
        .with_queries(|queries| queries.get_channel_ids_by_keytag(&args.add_vkey, &args.tag))?;
    println!(
        "Found {} channel(s) for keytag {:?} and add_vkey {:?}\n",
        channel_ids.len(),
        args.tag,
        args.add_vkey
    );
    let threads =
        store.with_queries(|queries| queries.get_threads_by_keytag(&args.add_vkey, &args.tag))?;
    match args.output_format {
        OutputFormat::Text => {
            println!("{:#?}", threads);
            Ok(())
        }
        OutputFormat::Json => {
            let s = serde_json::to_string_pretty(&threads)?;
            println!("{}", s);
            Ok(())
        }
        OutputFormat::Yaml => {
            let s = yaml_serde::to_string(&threads)?;
            println!("{}", s);
            Ok(())
        }
    }
}
