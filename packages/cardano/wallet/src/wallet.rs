//! `Wallet`: the surface every component in this crate depends on -
//! address, UTXOs, signing, submission - regardless of whether keys live
//! in-process (`Embedded`) or in a browser extension (`Cip30`, wasm32
//! only). Backend choice is a build-time decision, so this stays a plain
//! `trait` with `impl Future` returns rather than paying for `dyn`-safety
//! nobody needs.

use cardano_sdk::{
    Address, Hash, Input, NetworkId, Output, Signature, Transaction, Value, VerificationKey,
    address::kind, transaction::state,
};
use std::{collections::BTreeMap, future::Future};

/// Based on CIP-30. At least permits a CIP-30 wallet to be wrapped and impl this trait.
pub trait Wallet {
    type Error: std::error::Error + Send + Sync + 'static;

    fn network_id(&self) -> impl Future<Output = Result<NetworkId, Self::Error>>;

    /// `api.getChangeAddress()`. The wallet's preferred address for receiving change
    fn change_address(&self) -> impl Future<Output = Result<Address<kind::Any>, Self::Error>>;

    /// `api.getCollateral({ amount })`. UTxOs the wallet puts up as collateral for a script
    /// transaction: key-locked, ada only, together worth at least `amount` lovelace, and no more
    /// of them than a transaction may carry (see [`select_collateral`]). `None` if it has no such
    /// set.
    ///
    /// The default picks from [`Self::utxos`]; a wallet that keeps collateral of its own, as CIP-30
    /// wallets do, overrides it.
    fn collateral(
        &self,
        amount: u64,
    ) -> impl Future<Output = Result<Option<BTreeMap<Input, Output>>, Self::Error>> {
        async move {
            Ok(self
                .utxos(None)
                .await?
                .and_then(|utxos| select_collateral(&utxos, amount)))
        }
    }

    /// `api.getUtxos(value, paginate)`. Pagination is not honored.
    /// `value`, when given, IS honored and returns `None` if the wallet cannot satisfy value
    fn utxos(
        &self,
        value: Option<Value<u64>>,
    ) -> impl Future<Output = Result<Option<BTreeMap<Input, Output>>, Self::Error>>;

    /// `api.signTx(tx, partialSign: true)`. Always requests a partial signature
    fn sign_tx(
        &self,
        tx: &Transaction<state::ReadyForSigning>,
    ) -> impl Future<Output = Result<(VerificationKey, Signature), Self::Error>>;

    /// Analogue to `api.submitTx(tx: cbor<transaction>): Promise<hash32>`.
    fn submit(
        &self,
        tx: &Transaction<state::ReadyForSigning>,
    ) -> impl Future<Output = Result<Hash<32>, Self::Error>>;
}

/// The most inputs a transaction may put up as collateral (the ledger's `maxCollateralInputs`).
pub const MAX_COLLATERAL_INPUTS: usize = 3;

/// Picks collateral of `amount` lovelace from `utxos`, which are taken to be the wallet's own.
///
/// What qualifies: ada only (collateral that carries tokens needs a return output, which a
/// wallet shouldn't assume), carrying no reference script (that would tie up something worth
/// more than its lovelace), and no more than [`MAX_COLLATERAL_INPUTS`] of them.
///
/// Among those, the smallest single UTxO that covers `amount`, so the large ones stay free to
/// fuel transactions. Failing that, the largest few that together do. `None` if neither.
pub fn select_collateral(
    utxos: &BTreeMap<Input, Output>,
    amount: u64,
) -> Option<BTreeMap<Input, Output>> {
    let mut candidates: Vec<(&Input, &Output)> = utxos
        .iter()
        .filter(|(_, output)| {
            output.script().is_none()
                && output
                    .value()
                    .assets()
                    .values()
                    .flat_map(|assets| assets.values())
                    .all(|quantity| *quantity == 0)
        })
        .collect();

    let lovelace = |(_, output): &(&Input, &Output)| output.value().lovelace();

    if let Some(single) = candidates
        .iter()
        .filter(|c| lovelace(c) >= amount)
        .min_by_key(|c| lovelace(c))
    {
        return Some(BTreeMap::from([(single.0.clone(), single.1.clone())]));
    }

    candidates.sort_by_key(|c| std::cmp::Reverse(lovelace(c)));
    let mut total = 0u64;
    let mut picked = BTreeMap::new();
    for (input, output) in candidates.into_iter().take(MAX_COLLATERAL_INPUTS) {
        total = total.saturating_add(output.value().lovelace());
        picked.insert(input.clone(), output.clone());
        if total >= amount {
            return Some(picked);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use cardano_sdk::{Address, Hash, NetworkId, Value, VerificationKey, address::kind};

    fn input(n: u8) -> Input {
        Input::new(Hash::from([n; 32]), 0)
    }

    fn address() -> Address<kind::Any> {
        VerificationKey::from([5u8; 32])
            .to_address(NetworkId::TESTNET)
            .into()
    }

    fn ada(lovelace: u64) -> Output {
        Output::new(address(), Value::new(lovelace))
    }

    fn token(lovelace: u64) -> Output {
        let assets = BTreeMap::from([(
            Hash::<28>::from([1u8; 28]),
            BTreeMap::from([(b"t".to_vec(), 5u64)]),
        )]);
        Output::new(address(), Value::new(lovelace).with_assets(assets))
    }

    fn utxos(outputs: &[(u8, Output)]) -> BTreeMap<Input, Output> {
        outputs
            .iter()
            .cloned()
            .map(|(n, o)| (input(n), o))
            .collect()
    }

    fn chosen(picked: &Option<BTreeMap<Input, Output>>) -> Vec<Input> {
        picked.iter().flatten().map(|(i, _)| i.clone()).collect()
    }

    #[test]
    fn the_smallest_single_utxo_that_covers_it() {
        let wallet = utxos(&[
            (1, ada(50_000_000)),
            (2, ada(6_000_000)),
            (3, ada(9_000_000)),
        ]);
        assert_eq!(
            chosen(&select_collateral(&wallet, 5_000_000)),
            vec![input(2)]
        );
        assert_eq!(
            chosen(&select_collateral(&wallet, 7_000_000)),
            vec![input(3)]
        );
    }

    #[test]
    fn no_single_one_does_so_the_largest_few_together() {
        let wallet = utxos(&[
            (1, ada(2_000_000)),
            (2, ada(3_000_000)),
            (3, ada(4_000_000)),
        ]);
        let picked = select_collateral(&wallet, 6_000_000);
        // 4 + 3 covers it: the two largest, and not the 2.
        assert_eq!(chosen(&picked), vec![input(2), input(3)]);
    }

    #[test]
    fn at_most_the_ledger_limit_of_inputs() {
        let many = utxos(&[
            (1, ada(1_000_000)),
            (2, ada(1_000_000)),
            (3, ada(1_000_000)),
            (4, ada(1_000_000)),
        ]);
        // Four together would do it; three is all a transaction may carry.
        assert!(select_collateral(&many, 4_000_000).is_none());
        assert!(select_collateral(&many, 3_000_000).is_some());
    }

    #[test]
    fn utxos_with_tokens_are_not_collateral() {
        let wallet = utxos(&[(1, token(90_000_000)), (2, ada(2_000_000))]);
        assert!(select_collateral(&wallet, 5_000_000).is_none());
        assert_eq!(
            chosen(&select_collateral(&wallet, 2_000_000)),
            vec![input(2)]
        );
        assert!(select_collateral(&BTreeMap::new(), 1).is_none());
    }
}
