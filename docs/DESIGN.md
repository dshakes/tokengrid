# Design: a decision plane for inference

Diagrams: [index.html](index.html).
Status: stages 0 and 1 built and tested against a simulated cluster. Nothing has run on a real fleet.

## Thesis

Open source already has the mechanisms: gateways, llm-d and Dynamo, Kueue,
sleep and wake, batch gateways. It has no single place that measures all of it
and decides across it. This project is that place. It owns no request path and
replaces none of those systems.

```mermaid
flowchart TB
  subgraph OPERATE[Operate: agents]
    A1[measure] --- A2[capacity] --- A3[incident] --- A4[onboarding]
  end
  subgraph DECIDE[Decide]
    P[portfolio planner] --- R[routing policy] --- Q[quality gate] --- F[forecast] --- T[twin replay]
  end
  subgraph TRUTH[Truth: the measured model]
    C[capacity curves] --- E[eval scores] --- M[prices, limits, reliability]
  end
  subgraph ACT[Act: adapters]
    L[llm-d] --- K[Kueue] --- S[sleep/wake] --- B[batch gateway] --- D[Dynamo] --- G[gateways] --- V[providers]
  end
  OPERATE -->|proposals| DECIDE
  TRUTH --> DECIDE
  DECIDE -->|plans| ACT
  ACT -->|evidence| TRUTH
  X[apps → gateway → llm-d router → model servers]:::path
  classDef path stroke-dasharray: 5 5
```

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

```mermaid
flowchart LR
  O[OTLP · Prometheus · K8s watch · provider usage] --> I[Ingest<br/>async, streaming]
  I --> EL[(Event log<br/>append-only)]
  EL --> TS[(Truth store)]
  EL --> PL[Planner]
  EL --> AG[Agents]
  EL --> AU[Audit<br/>hash-chained]
  PL --> AC[Adapters]
  AC -->|result events| EL
```

Event types: `observed`, `measured`, `proposed`, `approved`, `applied`, `verified`, `rolled_back`.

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

```mermaid
sequenceDiagram
  participant Ag as Agent
  participant Tw as Twin
  participant Po as Policy
  participant Ad as Adapter (llm-d)
  participant Fl as Fleet
  Ag->>Ag: hypothesis: tail models can share two L40S
  Ag->>Fl: benchmark and eval on idle GPUs
  Fl-->>Ag: capacity curve, eval scores
  Ag->>Tw: proposed plan
  Tw-->>Po: replay of 7 days: gain, risk
  Po-->>Ad: allowed at this autonomy level
  Ad->>Fl: canary apply
  Fl-->>Ad: latency target held
  Ad->>Fl: full apply (or roll back)
```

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

```mermaid
flowchart TB
  subgraph Hub[Hub: three replicas]
    H1[leader by Lease] --- H2[(Postgres HA)] --- H3[(event log ×3)]
  end
  S1[Site controller · EKS us-east] -->|gRPC stream, mTLS| Hub
  S2[Site controller · EKS eu-west] -->|gRPC stream, mTLS| Hub
  S3[Site controller · other] -->|gRPC stream, mTLS| Hub
```

| Failure | Effect |
|---|---|
| Hub down | Sites keep the last plan |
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
- The Dynamo adapter is checked against a stand-in resource type with no operator behind it.
- Changing an llm-d scorer weight restarts the endpoint picker.
- Replay uses a flat capacity ceiling per GPU with no queueing; llm-d's simulator is the intended replacement.
- The stage 0 Prometheus path is untested against a live cluster; label names vary.
- "Agents choose what to measure next" has not been checked against prior art.
- Measurement traffic is indistinguishable from demand in engine metrics. Stage 1 must
  measure on replicas outside the serving pool, or stage 2 must exclude those windows.
- Earlier prototypes (failure planning, safe fill, commitment audit) are in
  `research/killtests/` in Python and would be ported only when their stage arrives.
