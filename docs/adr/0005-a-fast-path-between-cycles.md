# ADR 0005: a fast path between cycles

Status: accepted, 2026-12-30.

## Context

The controller plans from five-minute steps, so a burst inside one step went
unanswered until the next cycle, and a sleeping model was only woken by a
forecast. Both are the cases where waiting costs requests.

## Decision

`run --react N` checks every N seconds between cycles and may make two kinds of
change without waiting for the plan:

- Queue: a model server whose `vllm:num_requests_waiting` stayed above zero for
  30 seconds gets one more replica.
- Wake: `--wake-on TARGET=PROMQL` wakes a target that is at zero when the
  engineer's query returns a value above zero, for example a gateway's count of
  requests for that model in the last minute.

Limits, in code: scale-ups only; one per target per cycle; at most
`--react-max` (default 2) replicas above the count first found, so pods that are
ready and still queueing cannot grow a target without end; never a Deployment
that an HPA or KEDA scales (those are steered by their bounds); through the same
apply loop, so a replica that never becomes ready is rolled back and the
controller drops to proposing; a dry run without `--approve`. These changes are
judged on readiness alone, not latency: under a surge latency is already off
target, and removing the added replica would make it worse.

## Consequences

- Reaction time for these two cases is N seconds plus the model's start time,
  not the cycle plus a step.
- Requests that arrive while a model wakes still fail or wait at the gateway.
  Tokengrid is not in the request path (ADR 0001) and holds no requests.
- The fast path only adds. The next full cycle is what scales back down.
- It still polls. There is no watch and no push.
