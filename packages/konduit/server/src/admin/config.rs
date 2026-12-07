use crate::common;
use cardano_sdk::{Address, SigningKey, address::kind};
use konduit_claim::{decide, state};

pub struct Config {
    pub wallet: SigningKey,
    pub claim: state::Config,
    pub host_address: Address<kind::Shelley>,
}

impl Config {
    pub fn from_args(common: common::Args, admin: super::Args) -> Self {
        let common::Args {
            signing_key: wallet,
            host_address,
            ..
        } = common;
        let claim = state::Config {
            decide: decide::Config {
                min_single: admin.min_single,
                min_total: admin.min_total,
                panic_respond: crate::time::to_konduit_duration(admin.panic_respond),
            },
            window: state::Config::DEFAULT_WINDOW,
            grace: state::Config::DEFAULT_GRACE,
        };
        Self {
            wallet,
            claim,
            host_address,
        }
    }
}
