//! Plain txs, no channel and no queue: deploy the konduit validator as a reference script,
//! send value. Every utxo given is spent; what's left goes to the change address.

use cardano_sdk::{
    Address, ChangeStrategy, Output, ProtocolParameters, Transaction, Value, address::kind,
    transaction::state::ReadyForSigning,
};

use crate::{
    KONDUIT_VALIDATOR,
    queue::{BuildError, Utxos},
};

/// Puts the konduit validator at `host` as a reference script.
pub fn deploy(
    protocol_parameters: &ProtocolParameters,
    utxos: &Utxos,
    host: Address<kind::Any>,
    change_address: Address<kind::Any>,
) -> Result<Transaction<ReadyForSigning>, BuildError> {
    let outputs = vec![Output::to(host).with_plutus_script(KONDUIT_VALIDATOR.script.clone())];
    build(protocol_parameters, utxos, outputs, change_address)
}

/// Sends `value` to each receiver.
pub fn send(
    protocol_parameters: &ProtocolParameters,
    utxos: &Utxos,
    receivers: Vec<(Address<kind::Any>, Value<u64>)>,
    change_address: Address<kind::Any>,
) -> Result<Transaction<ReadyForSigning>, BuildError> {
    let outputs = receivers
        .into_iter()
        .map(|(address, value)| Output::new(address, value))
        .collect();
    build(protocol_parameters, utxos, outputs, change_address)
}

fn build(
    protocol_parameters: &ProtocolParameters,
    utxos: &Utxos,
    outputs: Vec<Output>,
    change_address: Address<kind::Any>,
) -> Result<Transaction<ReadyForSigning>, BuildError> {
    let inputs: Vec<_> = utxos.keys().map(|input| (input.clone(), None)).collect();
    Transaction::build(protocol_parameters, utxos, |tx| {
        tx.with_inputs(inputs.clone())
            .with_outputs(outputs.clone())
            .with_change_strategy(ChangeStrategy::as_last_output(change_address.clone()))
            .ok()
    })
    .map_err(|err| BuildError::Build(format!("{err:#}")))
}
