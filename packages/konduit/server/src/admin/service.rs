use std::{collections::BTreeMap, sync::Arc};

use crate::Invoices;
use crate::{
    channel::{self},
    db,
};
use async_trait::async_trait;
use cardano_connector::CardanoConnector;
use cardano_sdk::{
    Credential, Hash, Input, Output, SigningKey, Transaction, VerificationKey,
    transaction::state::ReadyForSigning,
};
use konduit_core::{Keytag, Lock, Receipt, Secret};
use konduit_rail::{Registry, commit};
use konduit_tx2::{
    Interval, KONDUIT_VALIDATOR, NetworkParameters, Queue,
    claim::{self, Policy},
    queue::Settings,
};

use super::{SyncApi, config::Config};

#[derive(Clone)]
pub struct Service<Connector: CardanoConnector + Send + Sync + 'static> {
    /// For the secrets a redemption needs. Which rail revealed one is
    /// not this service's business.
    rails: Arc<Registry>,
    invoices: Arc<Invoices>,
    cardano: Arc<Connector>,
    db: Arc<db::Db>,
    network_parameters: NetworkParameters,
    tx_preferences: Policy,
    script_utxo: (Input, Output),
    wallet: SigningKey,
}

impl<Connector: CardanoConnector + Send + Sync + 'static> Service<Connector> {
    pub async fn new(
        config: Config,
        rails: Arc<Registry>,
        invoices: Arc<Invoices>,
        cardano: Arc<Connector>,
        db: Arc<db::Db>,
    ) -> anyhow::Result<Self> {
        let Config {
            wallet,

            tx_preferences,
            host_address,
        } = config;
        // Treat network parameters as constants.
        // This will mean the service requires restarting
        // when a there is a protocol params change.
        let protocol_parameters = cardano.clone().protocol_parameters().await?;
        let network_id = cardano.network().into();
        let network_parameters = NetworkParameters {
            network_id,
            protocol_parameters,
        };
        // Treat reference script utxo as constant.
        // If this moves, the service needs to be restarted.
        let host_utxos = cardano
            .utxos_at(&host_address.payment(), host_address.delegation().as_ref())
            .await?;
        let script_candidates = host_utxos
            .iter()
            .filter_map(|(input, output)| {
                output
                    .script()
                    .map(|script| (input.clone(), Hash::<28>::from(script), script.version()))
            })
            .collect::<Vec<_>>();
        let Some(script_utxo) = host_utxos.into_iter().find(|(_, o)| {
            o.script()
                .is_some_and(|s| Hash::<28>::from(s) == KONDUIT_VALIDATOR.hash)
        }) else {
            let script_summary = if script_candidates.is_empty() {
                "none".to_string()
            } else {
                script_candidates
                    .iter()
                    .map(|(input, hash, version)| {
                        format!("{input} hash={hash} version={version:#}")
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };

            return Err(anyhow::anyhow!(
                "No reference script found at host address {}. Retrieved {} host UTxO(s); script candidates: {}. Expected script hash {}",
                host_address,
                script_candidates.len(),
                script_summary,
                KONDUIT_VALIDATOR.hash,
            ));
        };

        Ok(Self {
            rails,
            invoices,
            cardano,
            db,
            network_parameters,
            tx_preferences,
            script_utxo,
            wallet,
        })
    }

    /// These should be considered confirmed utxos,
    /// acceptable to be treated as retainers.
    async fn snapshot(&self) -> anyhow::Result<BTreeMap<Input, Output>> {
        let credential = Credential::from_script(KONDUIT_VALIDATOR.hash);
        let utxos = self.cardano.utxos_at(&credential, None).await?;
        Ok(utxos)
    }

    /// These should be considered confirmed utxos,
    /// acceptable to be treated as retainers.
    async fn wallet_utxos(&self) -> anyhow::Result<BTreeMap<Input, Output>> {
        let vkh = Hash::<28>::new(VerificationKey::from(&self.wallet));
        let credential = Credential::from_key(vkh);
        let utxos = self.cardano.utxos_at(&credential, None).await?;
        Ok(utxos)
    }

    /// Whatever secret is to be had for each lock: konduit's own, from a
    /// payment that ended here, or a rail's, from one it carried.
    async fn get_secrets(&self, locks: Vec<Lock>) -> Result<Vec<Secret>, anyhow::Error> {
        let now = crate::time::now()?;
        let mut secrets: Vec<Secret> = Vec::new();
        for lock in locks.into_iter() {
            if let Some(secret) = self.invoices.secret(&lock, now) {
                secrets.push(secret);
                continue;
            }
            for (_, rail) in self.rails.iter() {
                if let commit::Resolution::Success(secret) = rail.reveal(&lock).await {
                    secrets.push(secret);
                    break;
                }
            }
        }
        Ok(secrets)
    }

    /// TODO :: split this off
    #[tracing::instrument(level = "info", skip_all, err)]
    pub async fn unlocks(&self) -> Result<(), anyhow::Error> {
        // This is a silly implementation.
        let keytags = self.db.keys()?;
        tracing::info!(channels = keytags.len(), "unlocks: channels in db");
        for keytag in keytags.iter() {
            // FIXME : Race condition here
            let Some(channel) = self.db.get(keytag)? else {
                return Err(anyhow::anyhow!("Channel {} vanished", keytag));
            };
            tracing::info!(" CHANNEL :: {}", serde_json::to_string(&channel).unwrap());
            let Some(locks) = channel
                .receipt()
                .as_ref()
                .map(|r| r.lockeds().map(|x| x.lock().to_owned()).collect::<Vec<_>>())
            else {
                tracing::info!(%keytag, "unlocks: no receipt yet, skipping");
                continue;
            };
            if locks.is_empty() {
                tracing::info!(%keytag, "unlocks: receipt has no locked htlcs to unlock");
                continue;
            }
            let secrets = self.get_secrets(locks.clone()).await?;
            tracing::info!(
                %keytag,
                locked = locks.len(),
                revealed = secrets.len(),
                "unlocks: checked cln for revealed secrets"
            );
            if secrets.is_empty() {
                continue;
            }
            self.db.update(keytag, channel::apply_secrets(secrets))?;
        }
        Ok(())
    }

    // debug: this is a 2s-interval background ticker (see main.rs), so an
    // info-level span would announce itself every tick regardless of
    // whether there was anything to claim. No `err`: `InsufficientTotalGain`
    // with zero gain is an expected, silently-ignored "nothing to claim
    // yet" condition (see main.rs's admin-sync ticker) — blanket
    // error-logging here would spam that.
    #[tracing::instrument(level = "info", skip_all)]
    pub async fn claim(&self) -> Result<(), anyhow::Error> {
        let snapshot = self.snapshot().await?;
        let keys: Vec<Keytag> = self.db.keys()?;
        let channels = keys.len();
        let receipts = keys
            .into_iter()
            .filter_map(|k| {
                let channel = self.db.get(&k).ok().flatten()?;
                let receipt = channel.receipt().as_ref()?;
                Some((k, receipt.to_owned()))
            })
            .collect::<BTreeMap<_, _>>();
        tracing::info!(
            channels,
            with_receipt = receipts.len(),
            "claim: channels in db vs. ones with a receipt to claim against"
        );
        // FIXME :: This is the fudge. We treat tip as snapshot.
        // We are more likely to either:
        // - treat as confirmed something that will rollback
        // - use as an input a utxo that has already been spent.
        let fuel = self.wallet_utxos().await?;
        // Claims need only an upper bound: a cheque must outlive it, and a respond must land
        // before the close period is up. Short, to stay inside the node's ledger horizon.
        let interval = Interval::upper(
            crate::time::now()?
                .saturating_add(konduit_core::Duration::from_secs(Self::CLAIM_WINDOW_SECS)),
        );
        let mut tx = match self.build_claim(&snapshot, &receipts, &fuel, interval) {
            Ok(tx) => tx,
            Err(err) => {
                // Caller (the admin-sync ticker) decides how loudly to treat
                // this; log the detail here at info so it's not lost when
                // this is the silent "nothing to claim" case.
                tracing::info!(error = %err, "claim: no tx built this tick");
                return Err(err);
            }
        };
        tx.sign(&self.wallet);
        self.cardano.submit(&tx).await?;
        tracing::info!("tx submitted {}", tx.id());
        Ok(())
    }

    /// How far ahead a claim tx stays valid, in seconds.
    const CLAIM_WINDOW_SECS: u64 = 30;

    /// The claim tx over `channels`, paid from `fuel`. Errs with [`claim::InsufficientTotalGain`] when
    /// there's nothing worth claiming.
    fn build_claim(
        &self,
        channels: &BTreeMap<Input, Output>,
        receipts: &BTreeMap<Keytag, Receipt>,
        fuel: &BTreeMap<Input, Output>,
        interval: Interval,
    ) -> anyhow::Result<Transaction<ReadyForSigning>> {
        let mut settings = Settings::new(self.network_parameters.clone());
        settings.reference_utxo = Some(self.script_utxo.clone());
        settings.change_address = Some(
            VerificationKey::from(&self.wallet)
                .to_address(self.network_parameters.network_id)
                .into(),
        );
        let mut queue = Queue::new(settings);
        queue.replace_view(channels);

        let adaptor = VerificationKey::from(&self.wallet).into();
        for (input, want) in claim::claims(
            queue.channels(),
            &adaptor,
            receipts,
            &interval,
            &self.tx_preferences,
        )? {
            queue.propose_input(input, want)?;
        }
        Ok(queue.pick_and_build(interval, fuel, &BTreeMap::new())?)
    }

    // Same reasoning as `claim`: periodic ticker, caller decides how to
    // log its Result.
    #[tracing::instrument(level = "info", skip_all)]
    pub async fn sync(&self) -> Result<(), anyhow::Error> {
        self.unlocks().await?;
        self.claim().await?;
        Ok(())
    }
}

#[async_trait(?Send)]
impl<Connector: CardanoConnector + Send + Sync + 'static> SyncApi for Service<Connector> {
    async fn sync(&self) -> Result<(), anyhow::Error> {
        Service::sync(self).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::config::Config;
    use cardano_connector::CardanoConnector;
    use cardano_sdk::{
        Address, Credential, Hash, Input, Network, Output, PlutusScript, PlutusVersion,
        ProtocolParameters, PublicNetwork, SigningKey, Transaction, Value, address::kind,
        transaction::state,
    };
    use konduit_tx2::{KONDUIT_VALIDATOR, claim::Policy};
    use std::{collections::BTreeMap, sync::Arc};

    struct FakeConnector {
        network: PublicNetwork,
        protocol_parameters: Result<ProtocolParameters, String>,
        host_utxos: Result<BTreeMap<Input, Output>, String>,
    }

    impl FakeConnector {
        fn new(
            protocol_parameters: Result<ProtocolParameters, impl Into<String>>,
            host_utxos: Result<BTreeMap<Input, Output>, impl Into<String>>,
        ) -> Self {
            Self {
                network: PublicNetwork::Preview,
                protocol_parameters: protocol_parameters.map_err(Into::into),
                host_utxos: host_utxos.map_err(Into::into),
            }
        }
    }

    impl CardanoConnector for FakeConnector {
        fn network(&self) -> Network {
            self.network.into()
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
            let expected = test_host_address().payment();
            assert_eq!(payment, &expected);
            assert_eq!(delegation, test_host_address().delegation().as_ref());
            self.host_utxos.clone().map_err(anyhow::Error::msg)
        }

        async fn submit(
            &self,
            _transaction: &Transaction<state::ReadyForSigning>,
        ) -> anyhow::Result<()> {
            Ok(())
        }
    }

    fn tmp_db() -> db::Db {
        let file = tempfile::NamedTempFile::new().unwrap();
        db::Db::open(file.path().to_str().unwrap()).unwrap()
    }

    fn test_config() -> Config {
        let wallet = SigningKey::from([7; 32]);
        Config {
            wallet: wallet.clone(),
            tx_preferences: Policy {
                min_single: 1,
                min_total: 1,
            },
            host_address: test_host_address(),
        }
    }

    fn test_host_address() -> Address<kind::Shelley> {
        let payment = Credential::from_key(Hash::<28>::from([1; 28]));
        let delegation = Credential::from_key(Hash::<28>::from([2; 28]));
        Address::new(PublicNetwork::Preview.into(), payment).with_delegation(delegation)
    }

    fn script_output() -> Output {
        Output::new(test_host_address().into(), Value::new(5_000_000)).with_plutus_script(
            PlutusScript::new(
                PlutusVersion::V3,
                KONDUIT_VALIDATOR.script.script().to_vec(),
            ),
        )
    }

    fn host_utxos_with_reference_script() -> BTreeMap<Input, Output> {
        BTreeMap::from([(Input::new(Hash::<32>::from([9; 32]), 0), script_output())])
    }

    fn no_rails() -> Arc<Registry> {
        Arc::new(Registry::new())
    }

    fn no_invoices() -> Arc<Invoices> {
        Arc::new(Invoices::new(Default::default()))
    }

    #[tokio::test]
    async fn new_fails_when_protocol_parameters_cannot_be_loaded() {
        let connector = Arc::new(FakeConnector::new(
            Err("protocol parameters unavailable"),
            Ok::<_, &str>(host_utxos_with_reference_script()),
        ));

        let error = Service::new(
            test_config(),
            no_rails(),
            no_invoices(),
            connector,
            Arc::new(tmp_db()),
        )
        .await
        .err()
        .expect("missing protocol parameters should fail startup");

        assert!(
            error
                .to_string()
                .contains("protocol parameters unavailable")
        );
    }

    #[tokio::test]
    async fn new_fails_when_reference_script_is_missing() {
        let connector = Arc::new(FakeConnector::new(
            Ok::<_, &str>(ProtocolParameters::default()),
            Ok::<_, &str>(BTreeMap::new()),
        ));

        let error = Service::new(
            test_config(),
            no_rails(),
            no_invoices(),
            connector,
            Arc::new(tmp_db()),
        )
        .await
        .err()
        .expect("missing reference script should fail startup");

        let message = error.to_string();
        assert!(message.contains("No reference script found at host address"));
        assert!(message.contains("Retrieved 0 host UTxO(s)"));
    }

    #[tokio::test]
    async fn new_succeeds_with_protocol_parameters_and_reference_script() {
        let connector = Arc::new(FakeConnector::new(
            Ok::<_, &str>(ProtocolParameters::default()),
            Ok::<_, &str>(host_utxos_with_reference_script()),
        ));

        let service = Service::new(
            test_config(),
            no_rails(),
            no_invoices(),
            connector,
            Arc::new(tmp_db()),
        )
        .await;

        assert!(service.is_ok(), "startup smoke path should succeed");
    }
}
