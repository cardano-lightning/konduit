---
title: "L1 tests"
author: "@waalge"
date: 2026-08-10
tags:
  - l1
  - testing
---

## Context

At present the cli assumes role. This reflects user stories of users.
It is not easy to test with.

## Decision

Create

```sh
konduit-l1-tests ...
```

Aims:

- All txs sponsored by a single wallet
- Single adaptor, many consumers
- Multichannel Txs
- Semi-random scenarios
- Retry on failure including exit and restart
- Useful reporting

Example:

```toml
[connector]
network =
key =

[wallet]
key =

[[adaptors.0]]
key =

[consumers]
root_key =
n =

[[scenario.steps]]
party = "consumer"
kind = "open"

[[scenario.steps]]
party = "consumer"
kind = "open"
```

## Decent, counter, and comments

## Status

## Consequences
