//! The io side: finds the reference script, reads the chain, the wallet and the clock, ticks
//! the [`State`], signs and submits. What we know of each channel off chain (receipts, and
//! whether it still backs the server) comes from the caller.

use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use cardano_connector::CardanoConnector;
use cardano_sdk::{
    Address, Credential, Hash, Input, Output, SigningKey, VerificationKey, address::kind,
};
use konduit_core::{Duration, Keytag};
use konduit_tx2::{
    KONDUIT_VALIDATOR, NetworkParameters,
    queue::{BuildConfig, Settings},
};

use crate::{
    decide::Claimable,
    state::{self, State, Tick},
};

pub struct Config {
    pub wallet: SigningKey,
    /// Where the konduit validator's reference script lives.
    pub host_address: Address<kind::Shelley>,
    pub state: state::Config,
    pub build: BuildConfig,
}

/// What a tick did, sent tx included.
#[derive(Debug)]
pub struct Report {
    pub tick: Tick,
    /// The claim tx submitted this tick.
    pub submitted: Option<Hash<32>>,
    /// Txs sent and not yet seen to land or die.
    pub in_flight: usize,
}

pub struct Claimer<C: CardanoConnector> {
    cardano: Arc<C>,
    wallet: SigningKey,
    state: State,
}

impl<C: CardanoConnector> Claimer<C> {
    /// Reads the protocol parameters and finds the reference script once: either changing
    /// means a restart.
    pub async fn new(config: Config, cardano: Arc<C>) -> anyhow::Result<Self> {
        let Config {
            wallet,
            host_address,
            state,
            build,
        } = config;
        let network_parameters = NetworkParameters {
            network_id: cardano.network().into(),
            protocol_parameters: cardano.protocol_parameters().await?,
        };
        let reference_utxo = find_reference_script(cardano.as_ref(), &host_address).await?;
        let vkey = VerificationKey::from(&wallet);
        let mut settings = Settings::new(network_parameters.clone());
        settings.build_config = build;
        settings.reference_utxo = Some(reference_utxo);
        settings.change_address = Some(vkey.to_address(network_parameters.network_id).into());
        Ok(Self {
            cardano,
            state: State::new(settings, vkey.into(), state),
            wallet,
        })
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// One tick over what we know of each channel off chain.
    pub async fn tick(
        &mut self,
        claimables: &BTreeMap<Keytag, Claimable>,
    ) -> anyhow::Result<Report> {
        let view = self
            .cardano
            .utxos_at(&Credential::from_script(KONDUIT_VALIDATOR.hash), None)
            .await?;
        let wallet = Credential::from_key(Hash::<28>::new(VerificationKey::from(&self.wallet)));
        let fuel = self.cardano.utxos_at(&wallet, None).await?;
        let mut tick = self.state.tick(&view, &fuel, claimables, now()?)?;
        let mut submitted = None;
        if let Some(tx) = tick.tx.as_mut() {
            tx.sign(&self.wallet);
            let id = tx.id();
            if let Err(err) = self.cardano.submit(tx).await {
                self.state.rejected(&id);
                return Err(err.context(format!("submitting claim tx {id}")));
            }
            submitted = Some(id);
        }
        Ok(Report {
            tick,
            submitted,
            in_flight: self.state.in_flight(),
        })
    }
}

fn now() -> anyhow::Result<Duration> {
    let since = SystemTime::now().duration_since(UNIX_EPOCH)?;
    Ok(Duration::from_millis(since.as_millis() as u64))
}

async fn find_reference_script<C: CardanoConnector>(
    cardano: &C,
    host_address: &Address<kind::Shelley>,
) -> anyhow::Result<(Input, Output)> {
    let host_utxos = cardano
        .utxos_at(&host_address.payment(), host_address.delegation().as_ref())
        .await?;
    let candidates = host_utxos
        .iter()
        .filter_map(|(input, output)| {
            output
                .script()
                .map(|script| (input.clone(), Hash::<28>::from(script), script.version()))
        })
        .collect::<Vec<_>>();
    if let Some(found) = host_utxos.into_iter().find(|(_, o)| {
        o.script()
            .is_some_and(|s| Hash::<28>::from(s) == KONDUIT_VALIDATOR.hash)
    }) {
        return Ok(found);
    }
    let summary = if candidates.is_empty() {
        "none".to_string()
    } else {
        candidates
            .iter()
            .map(|(input, hash, version)| format!("{input} hash={hash} version={version:#}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    Err(anyhow::anyhow!(
        "No reference script found at host address {}. Retrieved {} host UTxO(s); script candidates: {}. Expected script hash {}",
        host_address,
        candidates.len(),
        summary,
        KONDUIT_VALIDATOR.hash,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cardano_sdk::{
        Network, PlutusScript, PlutusVersion, ProtocolParameters, PublicNetwork, Transaction,
        Value, transaction::state as tx_state,
    };

    struct FakeConnector {
        protocol_parameters: Result<ProtocolParameters, String>,
        host_utxos: BTreeMap<Input, Output>,
    }

    impl CardanoConnector for FakeConnector {
        fn network(&self) -> Network {
            PublicNetwork::Preview.into()
        }

        async fn health(&self) -> anyhow::Result<String> {
            Ok("ok".to_string())
        }

        async fn protocol_parameters(&self) -> anyhow::Result<ProtocolParameters> {
            self.protocol_parameters.clone().map_err(anyhow::Error::msg)
        }

        async fn utxos_at(
            &self,
            payment: &Credential,
            delegation: Option<&Credential>,
        ) -> anyhow::Result<BTreeMap<Input, Output>> {
            assert_eq!(payment, &host_address().payment());
            assert_eq!(delegation, host_address().delegation().as_ref());
            Ok(self.host_utxos.clone())
        }

        async fn submit(
            &self,
            _transaction: &Transaction<tx_state::ReadyForSigning>,
        ) -> anyhow::Result<()> {
            Ok(())
        }
    }

    fn host_address() -> Address<kind::Shelley> {
        let payment = Credential::from_key(Hash::<28>::from([1; 28]));
        let delegation = Credential::from_key(Hash::<28>::from([2; 28]));
        Address::new(PublicNetwork::Preview.into(), payment).with_delegation(delegation)
    }

    fn config() -> Config {
        Config {
            wallet: SigningKey::from([7; 32]),
            host_address: host_address(),
            state: state::Config {
                decide: crate::decide::Config {
                    min_single: 1,
                    min_total: 1,
                    panic_respond: Duration::from_secs(600),
                },
                window: Duration::from_secs(30),
                grace: Duration::from_secs(60),
            },
            build: BuildConfig::default(),
        }
    }

    fn with_reference_script() -> BTreeMap<Input, Output> {
        let output = Output::new(host_address().into(), Value::new(5_000_000)).with_plutus_script(
            PlutusScript::new(
                PlutusVersion::V3,
                KONDUIT_VALIDATOR.script.script().to_vec(),
            ),
        );
        BTreeMap::from([(Input::new(Hash::<32>::from([9; 32]), 0), output)])
    }

    async fn new(
        protocol_parameters: Result<ProtocolParameters, &str>,
        host_utxos: BTreeMap<Input, Output>,
    ) -> anyhow::Result<Claimer<FakeConnector>> {
        let cardano = FakeConnector {
            protocol_parameters: protocol_parameters.map_err(str::to_string),
            host_utxos,
        };
        Claimer::new(config(), Arc::new(cardano)).await
    }

    #[tokio::test]
    async fn new_fails_without_protocol_parameters() {
        let err = new(
            Err("protocol parameters unavailable"),
            with_reference_script(),
        )
        .await
        .err()
        .expect("fails");
        assert!(err.to_string().contains("protocol parameters unavailable"));
    }

    #[tokio::test]
    async fn new_fails_without_the_reference_script() {
        let err = new(Ok(ProtocolParameters::default()), BTreeMap::new())
            .await
            .err()
            .expect("fails");
        let message = err.to_string();
        assert!(message.contains("No reference script found at host address"));
        assert!(message.contains("Retrieved 0 host UTxO(s)"));
    }

    #[tokio::test]
    async fn new_finds_the_reference_script() {
        assert!(
            new(Ok(ProtocolParameters::default()), with_reference_script())
                .await
                .is_ok()
        );
    }
}
