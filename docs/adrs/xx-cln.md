---
title: "Cardano Lightning (Network) Template"
author: "@you"
date: 2026-08-29
tags:
  - optional
---

## Context

Most of what konduit does is agnostic to the invoices.
We've known this for sometime.

The current codebase "hardcodes" the assumption of a BLN invoice being _the_ way to pay with onward routing.
We want a first pass at extending pay to simple (transparent) routing that is Cardano native.

## Decision

### Payme

The payme (ie pay request aka invoice) is from payer (Consumer) to payee (Merchant).
For a first draft, this will be public.

```rust
// POST <payee-base>/cln/payme
pub struct Request {
    amount: u64,
}

#[derive(Encode, Decode)]
pub struct Response {
    #[n(0)]
    payee: VerifyingKey,
    #[n(1)]
    amount: u64,
    #[n(2)]
    lock: Lock,
    #[n(3)]
    timeout: Duration,
}
```

The merchant server must store a lookup table: `lock : { secret, timeout, amount }`

### Quote

The response is precisely the `ClnTemplate` (json or cbor based on accept type).

To request quote for payment:

```rust
// Post <adaptor>/ch/x/cln/quote
pub struct Request {
    #[n(0)]
    payee: VerifyingKey,
    #[n(1)]
    amount: u64,
}
```

On receiving a request, Adaptor looks up payee.
If channel exists, the same request is forwarded.
Adaptor does not need to verify the channel even exists:
Merchant can assess all qualifying criteria, and exercise their own disgression
as to whether such a payment would be backed.

```rust
pub struct Response {
    // Estimated routing fee
    #[n(0)]
    fee: u64,
    // Relative timeout
    #[n(1)]
    timeout: Duration,
}
```

On a relaying a reponse, Adaptor must add their fee and relative timeout.

### Commit (Cheque)

To commit to payment:

```rust
// Post <adaptor>/ch/x/cln/commit
pub struct Request {
    #[n(0)]
    cheque: Locked,
    #[n(1)]
    payee: VerifyingKey,
    #[n(2)]
    amount: u64,
}

pub struct Response {
    // None if pending but not failed.
    #[n(0)]
    secret: Option<Secret>
}
```

This diverges from the current behaviour used for BLN.
The latter has demonstrated that it is unecessary "clever" and cumbersome to work with.

### Squash

It remains for Adaptor to squash the unlocked cheques in channel with Merchant.
Likewise, Consumer with Adaptor. This operates just like the existing case.

### Routing

We consider only one-hop routing: Consumer -> Adaptor -> Merchant.

Adaptor must have a channel to Merchant in order to pay.

The role of the `bln-client` is swapped out for an analogous service to match our needs here.

For Mechant, this component records pay requests made, and queried whenever `self.key == payee`.  
For Adaptor, this has a lookup of known payees (ie outbound channels).

For Adaptor, an inbound quote request must be relayed (ie triggers an outbound quote request).
Thus, this looks like a `konduit_client::l2`.

### Design

Loosely, there is a single component for all receivers of requests.
That is, Merchat will run the same `konduit-server` as Adaptor.

`cln-server`. It should run headless, and also plug into the existing `konduit-server`.

We need two extra persistent tables: `pay_requests` isssued, and `payees`.

For a first draft:

- `pay_requests`: can be in memory (this is not unsafe, just inconvenient). The data and structure is described above.
- `payees`: A simple `payee_key : url` will suffice.

## Decent, counter, and comments

.

## Status

Proposed

## Consequences

It would have been prudent to do this after the prep of `konduit-wire` but progress has stalled.
