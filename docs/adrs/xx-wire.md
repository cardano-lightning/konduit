---
title: "Wire"
author: "@waalge"
date: 2026-07-08
tags:
  - wire
  - server
  - client
---

## Context

Current server API has problems.

Examples:

- No auth
- Squash used as handshake
- Pay responds with squash proposal which is a curve ball.
- Quote and Pay are decoupled: it works as long as clients don't do weird things,
  and it doesn't prevent weird things.

## Decision

> This section describes our response to these forces. It is stated in full
> sentences, with active voice. "We will …"

## Decent, counter, and comments

> A new section I, @waalge, just inserted.

## Status

> A decision may be "proposed" if the project stakeholders haven't agreed with
> it yet, or "accepted" once it is agreed. If a later ADR changes or reverses a
> decision, it may be marked as "deprecated" or "superseded" with a reference to
> its replacement.

## Consequences

> This section describes the resulting context, after applying the decision. All
> consequences should be listed here, not just the "positive" ones. A particular
> decision may have positive, negative, and neutral consequences, but all of
> them affect the team and project in the future.
