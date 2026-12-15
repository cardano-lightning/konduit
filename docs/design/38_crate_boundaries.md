# Konduit crate boundaries: migration record

This records the current layout after removing `konduit-tmp`. It complements
[`plan-konduit-recrate.md`](../../plan-konduit-recrate.md), which tracks the
remaining Cardano SDK dependency work.

## Current package ownership

| Package                                  | Responsibility                                                                                                                                                                                                                                            |
| ---------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `konduit-core` (`packages/konduit/core`) | Shared protocol/domain types, Plutus/on-chain encodings, keytag, inbound receipt state, and byte-oriented Serde helpers.                                                                                                                                  |
| `konduit-l1-dto`                         | L1-facing types. `L1Channel` carries amount, full core `Constants`, and `Stage`; `PossibleStep` describes available L1 actions.                                                                                                                           |
| `konduit-l2-dto`                         | Shared consumer/provider API DTOs. Public types are namespaced by operation (`info`, `quote`, `pay`, `receipt`, `squash`), with `Request`, `Response`, and operation `Result`/`Error` names where applicable. Rail instructions remain opaque bytes here. |
| `cln-dto`                                | CLN-specific interface DTOs: `quote::Request`, `commit::Request`, and `invoice::{Request,Response}`. Used by client, server, and WASM without pulling in the CLN runtime.                                                                                 |
| `konduit-tx`                             | General transaction construction; independent of indexer/client/server. Also currently owns Cardano/core key/signature conversions.                                                                                                                       |
| `konduit-indexer`                        | L1 observation and persistence; independent of `konduit-tx`, with `konduit-l1-dto` available for L1 views/actions.                                                                                                                                        |
| `konduit-client`                         | Consumer-side workflows and transport. Its generic L2 API only handles the selected rail name and opaque instruction bytes.                                                                                                                               |
| `konduit-server`                         | Provider-side L2 API, invoicent orchestration, storage, and L1 service orchestration.                                                                                                                                                                     |
| `cln-rail`                               | CLN runtime implementation and outbound receipt ledger. It consumes `cln-dto`; it is not a dependency of WASM.                                                                                                                                            |

The main dependency constraints are:

```text
konduit-core
├── konduit-l1-dto ──┬── konduit-tx
│                    ├── konduit-indexer
│                    ├── konduit-client
│                    └── konduit-server
└── konduit-l2-dto ───── konduit-client, konduit-server

cln-dto ──────────────── cln-rail, client (CLN feature), server, wasm
cln-rail ─────────────── client (CLN feature), server
```

`konduit-tx` and `konduit-indexer` do not depend on one another. `konduit-l1-dto`
and `konduit-l2-dto` do not depend on each other.

## Important distinctions

- `AdaptorChannelParameters` is provider policy/config advertised by `/info`
  (`adaptor_key`, minimum close period, maximum tag length). It is not on-chain
  `Constants`.
- Full `Constants` stay defined in core. L1 DTO channel views include them;
  `L1Channel`'s serialized payload therefore differs from the old amount/stage
  shape.
- Generic L2 `quote::Request` carries an amount and opaque rail instruction
  bytes. `cln_dto::quote::Request` supplies the CLN payee instruction; the generic
  request passes its amount separately into the rail. `cln_dto::commit::Request`
  carries the CLN payee and downstream amount. `invoice` is CLN DTO, not generic
  L2 DTO.
- Core `Receipt` is inbound/provider state. The CLN rail's `Receipt` is outbound
  payer state with different synchronization rules. The wire representation is
  core `WireReceipt`, exposed to L2 consumers as `receipt::Response`.
- `konduit-data` was removed as a Cargo package name and Rust import; the
  package and directory are now `konduit-core` / `core`.

## Serialization and byte helpers

The L1 DTO, L2 DTO, and CLN DTO crates independently enable `serde` and `cbor`;
the DTO types remain available with either format disabled. `konduit-core`
retains unconditional Minicbor support for its canonical on-chain types and an
optional `serde` feature.

Use `konduit_core::serde::{bytes, option_bytes, vec_bytes}` for hex in
human-readable Serde formats and byte strings in binary Serde formats. The
module also has `display_fromstr` and `option_display_fromstr` for textual
configuration values. Konduit code no longer uses `serde_as` for these fields.

`VerifyingKey`'s Minicbor implementation remains manual in
`packages/konduit/core/src/crypto.rs`: it uses `bytes_iter()` and accepts
fragmented/indefinite byte strings. The `#[cbor(with = "minicbor::bytes")]`
array adapter decodes through a definite byte-string path, so replacing the
manual decoder would narrow accepted input.

## Cardano SDK dependency status

`konduit-l1-dto` has `cardano-sdk` only as a dev-dependency for constants/Plutus
conformance. `konduit-l2-dto` and `cln-dto` have no Cardano SDK dependency.
The stronger goal—`cardano-sdk` as a production dependency only in
`konduit-tx`—is not complete: core still has its optional PlutusData conversion
feature, and client/server/indexer/tx2/prompt/session still use SDK types. This
remains a distinct follow-up because those integrations expose SDK value/address
types at their current boundaries.

## Verification run

- `cargo check --workspace`
- `cargo test --workspace`
- DTO format matrix: each of `konduit-l1-dto`, `konduit-l2-dto`, and `cln-dto`
  checked with `--no-default-features --features serde` and with `cbor` alone.
- Core serde byte-container tests, L1 constants Plutus-CBOR conformance, DTO
  JSON/CBOR round-trips, and CLN rail quote/commit tests.
