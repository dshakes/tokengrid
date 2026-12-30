# Design: a decision plane for inference

Site: <https://dshakes.github.io/tokengrid/>. Docs: <https://dshakes.github.io/tokengrid/docs.html>. Components, one run step by step and the data model: <https://dshakes.github.io/tokengrid/architecture.html>.
Status: every stage has a first cut that runs in a lab with simulated GPUs. One run has been made on real GPUs (an A10G and a T4 on AWS, `lab/aws/`).

## Thesis

Open source already has the mechanisms: gateways, llm-d and Dynamo, Kueue,
sleep and wake, batch gateways. It has no single place that measures all of it
and decides across it. This project is that place. It owns no request path and
replaces none of those systems.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/how-dark.svg">
  <img src="assets/how-light.svg" alt="Tokengrid observes, measures, decides and acts on the gateway, router, model servers and batch queue, which keep serving without it" width="100%">
</picture>

## Rules that do not bend

| Rule | Consequence |
|---|---|
| Never in the request path | A control-plane outage leaves the last plan running |
| The measured model is the only input to a decision | No decision from a spec sheet or a one-off profile |
| Agents act only through a gate; deterministic code decides | Every change comes from a backtested plan or an allowed range, then verify and roll back ([ADR 0002](adr/0002-the-agent-acts-through-a-gate.md)) |
| Adapters, not replacements | If llm-d or Dynamo ships a planner, we drive theirs |
| Every write is reversible and reviewed | Server-side apply with an owner field, or a pull request |
| Sites dial out | No inbound access to a cluster |
| No surge on a reserved node | A full node has no spare GPU: changes replace in place or free a GPU first (found in the lab) |

## Event flow

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/events-dark.svg">
  <img src="assets/events-light.svg" alt="Sources become samples; the planner and agent choose; the gate allows; adapters apply and verify; every proposal and result is written to a hash-chained journal" width="100%">
</picture>

Journal events today: `proposed`, `applied`, `verified`, `rolled_back`, and each agent run's full transcript.

## llm-d first

| We read | We write | How |
|---|---|---|
| vLLM metrics (`vllm:generation_tokens_total`, first-token histogram, running requests) | nothing | Prometheus or OTLP |
| DCGM GPU use and type | nothing | Prometheus |
| llm-d router pool and queue state | scorer weights in `EndpointPickerConfig` | Staged rollout: the router reads config at startup |
| Kueue queue state | quotas | Server-side apply |
| Model state | replicas, sleep and wake | llm-d Fast Model Actuation or AIBrix |
| Batch backlog | pacing | Batch gateway settings |

Adapter contract, one trait for every integration:

```
observe() -> stream of events
dry_run(plan) -> diff
apply(plan, canary) -> change id
verify(change id) -> pass | fail
roll_back(change id)
```

## One decision, end to end

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/loop-dark.svg">
  <img src="assets/loop-light.svg" alt="Goal, agent, gate, apply, verify, journal; each result returns to the agent" width="100%">
</picture>

The whole sequence is one OpenTelemetry trace. Agent steps use the generative-AI
span conventions; the same data is served over MCP.

## Autonomy levels

| Level | The system may | Raised when |
|---|---|---|
| L0 | Report | Default |
| L1 | Propose plans as diffs | Stage 2 |
| L2 | Apply after a person approves | That action type has a clean record at L1 |
| L3 | Apply within agreed bounds | That action type has a clean record at L2 |

## Availability

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/sites-dark.svg">
  <img src="assets/sites-light.svg" alt="Place reads both clusters and writes one plan each; each cluster applies its own plan and the gateway weights move the traffic" width="100%">
</picture>

This is what runs today, and what `lab/xc.sh` checks with two clusters. `operate-fleet` does the same from one agent run that holds a kubeconfig per cluster (ADR 0004). The chart runs it as a hub inside a cluster (`fleet.clusters`); `lab/hub.sh` checks that.

| Failure | Effect |
|---|---|
| No new plan files | Sites keep the last plan |
| Site controller down | llm-d keeps routing on current settings |
| Bad plan | Canary fails verify and rolls back |
| Agent model unavailable | Planner and policy run without it; no new hypotheses |

## Stack

| Concern | Choice |
|---|---|
| Language | Rust 2024, `unsafe` forbidden, strict Clippy |
| Async, streaming | tokio; gRPC streams hub to site; OTLP in |
| Events | NATS JetStream, CloudEvents envelope |
| Cluster standards | Kubernetes controllers (kube-rs), server-side apply, Lease election, CRDs for plans |
| Contracts | Protobuf with buf |
| State | Postgres; object storage for benchmark runs |
| Solver | HiGHS |
| Security | rustls, SPIFFE, Cedar, signed releases with SBOM |
| Observability | OpenTelemetry with generative-AI spans; MCP endpoint |

Event log, hub and CRDs arrive with the stage that first needs them. Stage 0 is
one binary with none of them.

### What stands in for the planned pieces today

| Planned | Today | Replace when |
|---|---|---|
| NATS JetStream event log | Hash-chained journal file per site | Two controllers must agree on order |
| Hub server, gRPC streams | `place` writes one plan file per cluster; each site's `run` applies its own | Sites need plans pushed faster than a file sync |
| Postgres | Capacity curves and plans as JSON files | Curves are shared between teams |
| HiGHS solver | Greedy, cheapest per token first | Placement has constraints greedy gets wrong (anti-affinity, cluster-loss cover) |
| Learned forecast | Seasonal-naive: the most seen at the same point of earlier periods | Backtests show misses a model would catch |
| Wake on request | Wake on forecast only | A request-path signal exists (llm-d flow control queue depth) |

## Stages and gates

| Stage | Delivers | Ships only if |
|---|---|---|
| 0 Observe | Where reserved GPU-hours go; tokens within target per GPU-hour | Built |
| 1 Measure | Capacity curves and eval tables on the real fleet, run on idle GPUs | Stage 0 shows at least 15% of GPU-hours recoverable |
| 2 Advise | Plans as diffs, replayed against real traffic | Curves predict observed latency within 20% |
| 3 Act on GPUs | Applies through llm-d, Kueue, sleep and wake | Replay shows at least 10% more tokens within target per GPU-hour |
| 4 Providers | Quotas, overflow, context-aware failover through gateways | Stage 3 held its targets for four weeks |
| 5 Global | Multi-region, buying advice | A second site exists |

## Open risks

- Dynamo and llm-d roadmaps reach into fleet planning. Adapter-first is the hedge.
- Adapters are a maintenance load; each upstream release can break one.
- Provider routes are verified in the lab against the stand-in providers' own metrics. Real providers expose none, and LiteLLM's Prometheus metrics are enterprise-only, so a usage and error reader for the gateway is still needed.
- A gateway weight change restarts LiteLLM, because it reads its configuration at startup.
- Buying advice uses observed history only, not the forecast.
- The forecast cannot see a first-ever burst. The backtest reports it as a regression, and the gate then refuses to sleep that model.
- Lowering a Kueue quota does not evict jobs already admitted, so a woken model can wait for a GPU a batch job still holds.
- The Dynamo adapter is checked against the real 1.4.2 operator with Dynamo's mocker engine, not against Dynamo serving on GPUs.
- Changing an llm-d scorer weight restarts the endpoint picker.
- Replay uses a flat capacity ceiling per GPU with no queueing; llm-d's simulator is the intended replacement.
- The stage 0 Prometheus path is untested against a live cluster; label names vary.
- "Agents choose what to measure next" has not been checked against prior art.
- Measurement traffic is indistinguishable from demand in engine metrics. Stage 1 must
  measure on replicas outside the serving pool, or stage 2 must exclude those windows.
- Earlier prototypes (failure planning, safe fill, commitment audit) are in
  `research/killtests/` in Python and would be ported only when their stage arrives.
