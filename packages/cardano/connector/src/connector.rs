use cardano_sdk::{
    Credential, Input, Network, Output, ProtocolParameters, Transaction, transaction::state,
};
use std::collections::BTreeMap;

pub trait CardanoConnector {
    fn network(&self) -> Network;

    fn health(&self) -> impl Future<Output = anyhow::Result<String>>;

    fn protocol_parameters(&self) -> impl Future<Output = anyhow::Result<ProtocolParameters>>;

    /// If delegation is None then it _should_ be ignored:
    /// Any address with matching payment credential should be returned.
    fn utxos_at(
        &self,
        payment: &Credential,
        delegation: Option<&Credential>,
    ) -> impl Future<Output = anyhow::Result<BTreeMap<Input, Output>>>;

    fn submit(
        &self,
        transaction: &Transaction<state::ReadyForSigning>,
    ) -> impl Future<Output = anyhow::Result<()>>;
}

/// A connector shared is a connector. These let one connector serve several
/// owners (a session, and a wallet that submits through it) without a wrapper
/// type of their own.
macro_rules! delegate {
    ($($ty:ty),* $(,)?) => {$(
        impl<C: CardanoConnector + ?Sized> CardanoConnector for $ty {
            fn network(&self) -> Network {
                (**self).network()
            }

            fn health(&self) -> impl Future<Output = anyhow::Result<String>> {
                (**self).health()
            }

            fn protocol_parameters(&self) -> impl Future<Output = anyhow::Result<ProtocolParameters>> {
                (**self).protocol_parameters()
            }

            fn utxos_at(
                &self,
                payment: &Credential,
                delegation: Option<&Credential>,
            ) -> impl Future<Output = anyhow::Result<BTreeMap<Input, Output>>> {
                (**self).utxos_at(payment, delegation)
            }

            fn submit(
                &self,
                transaction: &Transaction<state::ReadyForSigning>,
            ) -> impl Future<Output = anyhow::Result<()>> {
                (**self).submit(transaction)
            }
        }
    )*};
}

delegate!(&C, std::sync::Arc<C>, std::rc::Rc<C>);
