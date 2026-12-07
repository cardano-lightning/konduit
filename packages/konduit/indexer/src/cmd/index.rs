use super::config::Config;

pub fn run(config: Config) -> anyhow::Result<()> {
    use konduit_indexer::{indexer::Indexer, store::sqlite::SqliteStore};
    let kupo = kupo_client::blocking::Client::new(&config.kupo_url)?;
    let store = {
        let conn = if config.db.in_memory {
            rusqlite::Connection::open_in_memory()?
        } else {
            rusqlite::Connection::open(&config.db.path)?
        };
        SqliteStore::new(conn)
    }?;
    let mut indexer = Indexer::new(
        store,
        kupo,
        konduit_indexer::indexer::Config {
            max_sync_retries: config.max_retries,
        },
    );
    indexer.sync()?;
    Ok(())
}
