use crate::{
    Bounds, ChannelUtxo, NetworkParameters, SteppedUtxos, Utxos, find_reference_script,
    to_verifying_key,
};
use cardano_sdk::{
    Address, Transaction, VerificationKey, address::kind, transaction::state::ReadyForSigning,
};
use konduit_core::{Constants, Duration, Stage, Tag};
use std::collections::BTreeMap;

pub struct OpenIntent {
    pub tag: Tag,
    pub sub_vkey: VerificationKey,
    pub close_period: Duration,
    pub amount: u64,
}

impl OpenIntent {
    fn constant(self, add_vkey: VerificationKey) -> Constants {
        Constants {
            tag: self.tag,
            add_vkey: to_verifying_key(add_vkey),
            sub_vkey: to_verifying_key(self.sub_vkey),
            close_period: self.close_period,
        }
    }
}

pub enum Intent {
    Add(u64),
    Close,
}

/// A transaction by the consumer who is also the wallet: its key owns the channels, takes the
/// change, and its outputs at its own address are the fuel (and collateral).
///
/// See [`tx_with`] when the one paying is not the consumer.
pub fn tx(
    network_parameters: &NetworkParameters,
    wallet: &VerificationKey,
    opens: Vec<OpenIntent>,
    intents: BTreeMap<Tag, Intent>,
    utxos: &Utxos,
    bounds: Bounds,
) -> Result<Transaction<ReadyForSigning>, crate::Error> {
    let wallet_address: Address<kind::Any> =
        wallet.to_address(network_parameters.network_id).into();

    let fuel = utxos
        .iter()
        .filter(|u| u.1.address() == &wallet_address)
        .map(|u| (u.0.clone(), u.1.clone()))
        .collect::<BTreeMap<_, _>>();

    tx_with(
        network_parameters,
        wallet,
        wallet_address,
        &fuel,
        &Utxos::new(),
        opens,
        intents,
        utxos,
        bounds,
    )
}

/// A transaction by `consumer`, paid for by whoever supplies `fuel`.
///
/// - `consumer`: the key whose channels are stepped, and who opens new ones.
/// - `change_address`, `fuel` and `collateral`: the payer's. Fees come out of the fuel, and what
///   is left goes back to the change address. `collateral` is what the payer puts up against a
///   failing script; if empty, the fuel inputs stand as it. None of them need have anything to do
///   with `consumer`.
/// - `utxos`: where to find the channels, and the reference script.
#[allow(clippy::too_many_arguments)]
pub fn tx_with(
    network_parameters: &NetworkParameters,
    consumer: &VerificationKey,
    change_address: Address<kind::Any>,
    fuel: &Utxos,
    collateral: &Utxos,
    opens: Vec<OpenIntent>,
    intents: BTreeMap<Tag, Intent>,
    utxos: &Utxos,
    bounds: Bounds,
) -> Result<Transaction<ReadyForSigning>, crate::Error> {
    let reference_utxo = find_reference_script(utxos);

    let consumer_channels = utxos
        .iter()
        .filter_map(|u| ChannelUtxo::try_from(u).ok())
        .filter(|u| u.data().constants().add_vkey == to_verifying_key(*consumer));

    let steppeds = consumer_channels
        .filter_map(|u| match u.data().stage() {
            Stage::Opened(_, _) => match intents.get(&u.data().constants().tag)? {
                Intent::Add(amount) => u.add(*amount).ok(),
                Intent::Close => u
                    .close(&bounds.upper.expect("Must have upper bound for close"))
                    .ok(),
            },
            Stage::Closed(_, _, _) => bounds.lower.and_then(|lower| u.elapse(&lower).ok()),
            Stage::Responded(_, pendings) => {
                if pendings.is_empty() {
                    u.end(bounds.lower.as_ref()).ok()
                } else {
                    bounds.lower.and_then(|lower| u.expire(&lower).ok())
                }
            }
        })
        .collect::<Vec<_>>();
    let steppeds = SteppedUtxos::from(steppeds);

    let opens = opens
        .into_iter()
        .map(|o| crate::Open::new(o.amount, o.constant(*consumer), None))
        .collect::<Vec<_>>();

    if opens.is_empty() && steppeds.inputs().is_empty() {
        return Err(crate::Error::Empty);
    }

    crate::tx::tx(
        network_parameters,
        reference_utxo.as_ref(),
        change_address,
        steppeds,
        opens,
        fuel,
        collateral,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use cardano_sdk::{Hash, Input, NetworkId, Output, ProtocolParameters, SigningKey, Value};

    fn vk(n: u8) -> VerificationKey {
        SigningKey::from([n; 32]).to_verification_key()
    }

    /// Someone other than the consumer pays: the fuel and the change are theirs, and the
    /// channel is the consumer's.
    #[test]
    fn a_payer_other_than_the_consumer_pays_and_the_consumer_owns_the_channel() {
        let network_parameters = NetworkParameters {
            network_id: NetworkId::TESTNET,
            protocol_parameters: ProtocolParameters::preprod(),
        };
        let (consumer, payer, adaptor) = (vk(1), vk(2), vk(3));
        let payer_address: Address<kind::Any> = payer.to_address(NetworkId::TESTNET).into();
        let consumer_address: Address<kind::Any> = consumer.to_address(NetworkId::TESTNET).into();

        let fuel_input = Input::new(Hash::from([9u8; 32]), 0);
        let fuel: Utxos = BTreeMap::from([(
            fuel_input.clone(),
            Output::new(payer_address.clone(), Value::new(200_000_000)),
        )]);

        let tx = tx_with(
            &network_parameters,
            &consumer,
            payer_address.clone(),
            &fuel,
            &Utxos::new(),
            vec![OpenIntent {
                tag: Tag::from(vec![1, 2, 3]),
                sub_vkey: adaptor,
                close_period: Duration::from_millis(86_400_000),
                amount: 50_000_000,
            }],
            BTreeMap::new(),
            &Utxos::new(),
            Bounds {
                lower: None,
                upper: None,
            },
        )
        .expect("a transaction");

        // Paid for from the payer's fuel, and nothing else.
        assert_eq!(tx.inputs().collect::<Vec<_>>(), vec![fuel_input.clone()]);
        assert_eq!(tx.collaterals().collect::<Vec<_>>(), vec![fuel_input]);

        // The change goes back to the payer. Nothing touches the consumer's own address.
        let outputs: Vec<_> = tx.outputs().collect();
        assert!(outputs.iter().any(|o| o.address() == &payer_address));
        assert!(outputs.iter().all(|o| o.address() != &consumer_address));

        // The channel itself: a script output locking the deposit.
        assert!(
            outputs
                .iter()
                .any(|o| o.address() != &payer_address && o.value().lovelace() >= 50_000_000),
            "an output at the validator holds the deposit"
        );
    }

    /// Collateral the payer sets aside is what stands as collateral: not the fuel.
    #[test]
    fn collateral_given_stands_as_collateral() {
        let network_parameters = NetworkParameters {
            network_id: NetworkId::TESTNET,
            protocol_parameters: ProtocolParameters::preprod(),
        };
        let (consumer, payer, adaptor) = (vk(1), vk(2), vk(3));
        let payer_address: Address<kind::Any> = payer.to_address(NetworkId::TESTNET).into();

        let fuel_input = Input::new(Hash::from([9u8; 32]), 0);
        let collateral_input = Input::new(Hash::from([8u8; 32]), 0);
        let fuel: Utxos = BTreeMap::from([(
            fuel_input.clone(),
            Output::new(payer_address.clone(), Value::new(200_000_000)),
        )]);
        let collateral: Utxos = BTreeMap::from([(
            collateral_input.clone(),
            Output::new(payer_address.clone(), Value::new(6_000_000)),
        )]);

        let build = |collateral: &Utxos| {
            tx_with(
                &network_parameters,
                &consumer,
                payer_address.clone(),
                &fuel,
                collateral,
                vec![OpenIntent {
                    tag: Tag::from(vec![1]),
                    sub_vkey: adaptor,
                    close_period: Duration::from_millis(86_400_000),
                    amount: 50_000_000,
                }],
                BTreeMap::new(),
                &Utxos::new(),
                Bounds {
                    lower: None,
                    upper: None,
                },
            )
            .expect("a transaction")
        };

        let given = build(&collateral);
        assert_eq!(given.inputs().collect::<Vec<_>>(), vec![fuel_input.clone()]);
        assert_eq!(
            given.collaterals().collect::<Vec<_>>(),
            vec![collateral_input]
        );

        // With none given, the fuel stands as collateral, as it always did.
        let none = build(&Utxos::new());
        assert_eq!(none.collaterals().collect::<Vec<_>>(), vec![fuel_input]);
    }

    /// The old shape, one key as everything, is the new shape with the key filled in thrice.
    #[test]
    fn consumer_as_payer_is_the_same_transaction() {
        let network_parameters = NetworkParameters {
            network_id: NetworkId::TESTNET,
            protocol_parameters: ProtocolParameters::preprod(),
        };
        let (key, adaptor) = (vk(1), vk(3));
        let address: Address<kind::Any> = key.to_address(NetworkId::TESTNET).into();
        let fuel: Utxos = BTreeMap::from([(
            Input::new(Hash::from([9u8; 32]), 0),
            Output::new(address.clone(), Value::new(200_000_000)),
        )]);
        let open = || OpenIntent {
            tag: Tag::from(vec![1]),
            sub_vkey: adaptor,
            close_period: Duration::from_millis(86_400_000),
            amount: 50_000_000,
        };
        let bounds = || Bounds {
            lower: None,
            upper: None,
        };

        let coupled = tx(
            &network_parameters,
            &key,
            vec![open()],
            BTreeMap::new(),
            &fuel,
            bounds(),
        )
        .unwrap();
        let decoupled = tx_with(
            &network_parameters,
            &key,
            address,
            &fuel,
            &Utxos::new(),
            vec![open()],
            BTreeMap::new(),
            &Utxos::new(),
            bounds(),
        )
        .unwrap();

        assert_eq!(coupled.id(), decoupled.id());
    }
}
