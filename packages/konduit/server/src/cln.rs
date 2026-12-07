pub use cln_rail::Config;

/// The rail from its config. None: a rail that can reach no one and has committed nothing,
/// so nothing to keep and nothing to persist.
pub fn build(config: Option<Config>) -> anyhow::Result<cln_rail::Ctx> {
    let config = config.unwrap_or_else(|| Config {
        signer: cln_rail::signer::Config {
            key: cln_rail::random::arr32(),
        },
        outbound: cln_rail::channels::Config {
            known_keys: vec![],
            channels: vec![],
        },
        known_commits: Default::default(),
    });
    cln_rail::Ctx::init(config).map_err(anyhow::Error::from)
}
