//! Test fixtures: keys, channels as utxos, a wallet.

use cardano_sdk::{
    Address, Hash, Input, NetworkId, Output, ProtocolParameters, SigningKey as CardanoSigningKey,
    Value, address::kind,
};
use konduit_core::{Constants, Duration, SigningKey, Stage, Tag, VerifyingKey};

use crate::{Channel, KONDUIT_VALIDATOR, NetworkParameters, konduit_address, queue::Utxos};

pub const CONSUMER: [u8; 32] = [1; 32];
pub const ADAPTOR: [u8; 32] = [2; 32];
pub const WALLET: [u8; 32] = [3; 32];

pub fn sk(seed: [u8; 32]) -> SigningKey {
    SigningKey::from(seed)
}

pub fn vk(seed: [u8; 32]) -> VerifyingKey {
    sk(seed).verifying_key()
}

pub fn network_parameters() -> NetworkParameters {
    NetworkParameters {
        network_id: NetworkId::TESTNET,
        protocol_parameters: ProtocolParameters::preprod(),
    }
}

pub fn constants(tag: u8) -> Constants {
    Constants {
        tag: Tag::from(vec![tag]),
        add_vkey: vk(CONSUMER),
        sub_vkey: vk(ADAPTOR),
        close_period: Duration::from_secs(3_600),
    }
}

pub fn channel(tag: u8, amount: u64, stage: Stage) -> Channel {
    Channel::new_ada(None, constants(tag), amount, stage)
}

pub fn input(n: u8, index: u64) -> Input {
    Input::new(Hash::from([n; 32]), index)
}

/// `channel` as the output carrying it.
pub fn output(channel: &Channel) -> Output {
    Output::new(
        konduit_address(NetworkId::TESTNET, channel.delegation().as_ref()).into(),
        channel.buffered_value(),
    )
    .with_datum({
        let bytes = minicbor::to_vec(channel.datum()).unwrap();
        minicbor::decode(&bytes).unwrap()
    })
}

pub fn wallet_address() -> Address<kind::Any> {
    CardanoSigningKey::from(WALLET)
        .to_verification_key()
        .to_address(NetworkId::TESTNET)
        .into()
}

/// The wallet's fuel: one utxo of `lovelace`.
pub fn fuel(lovelace: u64) -> Utxos {
    Utxos::from([(
        input(0xf0, 0),
        Output::new(wallet_address(), Value::new(lovelace)),
    )])
}

pub fn reference_utxo() -> (Input, Output) {
    (
        input(0xee, 0),
        Output::to(wallet_address()).with_plutus_script(KONDUIT_VALIDATOR.script.clone()),
    )
}
