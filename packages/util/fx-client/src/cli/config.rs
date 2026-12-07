pub use crate::Config;

impl Config {
    pub fn from_args(args: super::Args) -> Option<Self> {
        if let (Some(bitcoin), Some(ada)) = (args.bitcoin, args.ada) {
            return Some(Config::Fixed {
                base: args.base_currency,
                bitcoin,
                ada,
            });
        }
        if args.coin_gecko_token.is_some() || args.coin_gecko_public {
            return Some(Config::CoinGecko {
                token: args.coin_gecko_token,
                base: args.base_currency,
            });
        }
        if args.binance {
            return Some(Config::Binance {
                base: args.base_currency,
            });
        }
        if args.kraken {
            return Some(Config::Kraken {
                base: args.base_currency,
            });
        }
        None
    }
}
