# ADR 0007: the billing readers hold an admin key

Status: accepted, 2026-12-30.

## Context

Spend worked out from gateway token counts and a price file is an estimate. It
misses input and cached tokens and any traffic that bypasses the gateway. What
was billed is only in each provider's cost API, which needs an organization
admin key: a far stronger credential than anything else Tokengrid holds, sent to
two hosts it did not call for this before.

## Decision

`providers --billed` reads Anthropic's cost report and OpenAI's organization
costs. Limits, in code:

- Read-only: one `GET` endpoint per provider, nothing else.
- The key comes only from `ANTHROPIC_ADMIN_KEY` or `OPENAI_ADMIN_KEY`, never a
  flag, and is removed from error text. It is not logged or traced.
- HTTPS only; plain HTTP is accepted for `localhost` and `127.0.0.1`, for tests.
  Redirects are not followed. The base URL can be overridden with
  `TOKENGRID_ANTHROPIC_URL` and `TOKENGRID_OPENAI_URL`.
- Off unless asked for. The agent loop, the controller and the MCP server do not
  use it, so no model sees the key or can cause the call.

## Consequences

- Whoever sets the variable trusts this process, and any base URL override in its
  environment, with the organization's admin key.
- Both APIs report whole UTC days, so the window is coarser than the gateway's.
- The bill covers the whole organization; the difference from the estimate is not
  an error measure for the gateway alone.
- Anthropic marks the cost report as legacy, with a beta successor. Moving is a
  later change.
- Not yet run against either real API.
