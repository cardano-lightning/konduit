---
title: "Problem Details"
author: "@waalge"
date: 2026-05-26
tags:
  - error handling
  - http
  - cbor
---

## Context

We need a consistent error response format across HTTP APIs.
[RFC 9457](https://www.rfc-editor.org/rfc/rfc9457.html), Problem Details for
HTTP APIs) provides a well-specified, interoperable structure for this.

This came about during a broader exploration of how to version APIs and their
error contracts.

The `problem-details` crate family was implemented as an experiment, including
JSON/CBOR encodings and server integration. It was not integrated into the
Konduit L2 API. The current domain model and client error handling do not yet
justify the additional RFC contract, derive system, manifests, and content-type
negotiation.

## Decision

Defer adopting RFC 9457 for Konduit APIs. The `problem-details` crate family
remains an experimental, standalone implementation and is not the Konduit L2
error contract. Konduit will use its small domain-specific error representation
until there is a concrete interoperability need for RFC 9457.

Domain-problem responses use JSON with `slug`, `status`, and `detail`, even
when the request used CBOR for its successful-body codec. `slug` is the stable
machine-readable identifier; `detail` is diagnostic text, not a stable
contract. The HTTP status is authoritative. This intentionally small response
is not advertised as RFC 9457 and does not use its media types.

## Decent, counter, and comments

- **Comment**: Thin slicing ensures client (wasm) code cannot accidentally pull
  in server-side dependencies. `wire` carries no server deps by construction.

- **Comment**: We hope this structure — a `wire` crate plus an optional `server`
  integration crate — serves as a blueprint for future feature crates that need
  to straddle client and server targets.

An initial attempt experimented with tiny crates:

- `wire`: types and encoding only — safe for wasm/client targets
- `derive`: proc macros for implementing the wire traits
- `server`: server-side integrations (actix, etc) behind feature flags

This was primarily motivated on a misunderstanding regarding, wasm and feature
flags.

## Status

Accepted (adoption deferred)

## Consequences

- **Positive**: The live API remains focused on the domain errors it currently
  produces and on the client behavior it currently supports.
- **Negative**: Konduit errors are not RFC 9457 responses and should not be
  presented as such.
- **Negative**: The experimental helper crate remains in the workspace for its
  optional users, so its existence can still be mistaken for an adopted API
  standard unless its status is made explicit.
