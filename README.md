# Tokengrid

A decision plane for LLM inference. It keeps one measured model of capacity,
quality and cost, decides what runs where across reserved GPUs and providers,
and drives llm-d, Kueue, Dynamo and gateways to carry it out.

**Requests never pass through it.** If Tokengrid stops, the last plan keeps running.

> Status: pre-alpha. Stages 0 and 1 run against a simulated cluster.
> Nothing here has run on real GPUs yet.

```mermaid
flowchart TB
  subgraph TG[Tokengrid: the decision plane]
    direction LR
    O[Operate<br/>agents] --> D[Decide<br/>planner, quality gate, forecast]
    T[(Truth<br/>capacity curves, evals, prices)] --> D
    D --> A[Act<br/>adapters]
  end
  A -->|plans| X
  X -->|evidence| T
  subgraph X[Existing systems, kept as they are]
    direction LR
    G[Gateways] --- L[llm-d · Dynamo] --- K[Kueue · sleep/wake] --- P[Providers]
  end
  R[apps → gateway → llm-d router → model servers]:::path
  classDef path stroke-dasharray: 5 5
```

## Why

Open source already has the mechanisms: gateways route across providers, llm-d
and Dynamo serve on GPUs, Kueue queues batch work. No project measures all of it
in one place and decides across it. Tokengrid is that layer and replaces none of them.

## Stages

| Stage | Delivers | State |
|---|---|---|
| 0 Observe | Where reserved GPU-hours go: unallocated, cold model, spare, light, working | Built, tested end to end in the lab |
| 1 Measure | Capacity curve per model and GPU type from a stepped load test | Built, checked against the simulator's known limits |
| 2 Advise | Proposed replica counts per model and GPU type, from observed peak and measured capacity | First cut built: sizes each group on its own. Replay and cross-GPU moves not built |
| 3 Act on GPUs | Applies an approved plan one change at a time: verify, roll back on a miss, skip stale entries | First adapter built (Deployment replicas), tested end to end in the lab. llm-d weights, Kueue quotas and sleep/wake adapters not built |
| Agent | Capacity agent: reads the evidence through read-only tools, chooses headroom, says what to measure next. Proposes only | Built on the Claude API with hard turn and token ceilings; proposals naming anything not in the evidence are rejected. One live run on the lab |
| 4 Providers | Quotas, overflow and failover through gateways | Designed |
| 5 Global | Multi-region, buying advice, agents, self-service onboarding | Designed |

Each stage ships only if the one before shows a measured gain. See [docs/DESIGN.md](docs/DESIGN.md).

## Try it (no GPUs needed)

Needs Docker, kind, kubectl, helm, a Rust toolchain and `uv`.

```sh
lab/up.sh                 # kind + simulated A100/L40S GPUs + llm-d router + vLLM simulator + Kueue + Prometheus
lab/replay.sh             # replay the public Azure LLM trace through the llm-d router (1 hour)
lab/e2e.sh                # stage 0: assert the observer sees the lab's known layout
lab/sweep.sh mid          # stage 1: step the load on one model server
cargo run -- curve lab/.cache/sweep/mid --model lab/mid --gpu-type NVIDIA-L40S --ttft 1.0
cargo run -- --advise lab/.cache/curves prom --url http://127.0.0.1:19090 --hours 3   # stage 2: proposed changes
cargo run -- --advise lab/.cache/curves --agent prom --url http://127.0.0.1:19090 --hours 1  # agent proposal (calls the Claude API)
cargo run -- apply advice.json --namespace lab --prom http://127.0.0.1:19090            # stage 3: dry run
cargo run -- apply advice.json --namespace lab --prom http://127.0.0.1:19090 --approve  # apply, verify, roll back on a miss
lab/up.sh down
```

```mermaid
flowchart LR
  TR[Azure public trace] --> IP[inference-perf] --> RT[llm-d router]
  RT --> H[hot ×3 · A100]
  subgraph Lab[kind cluster, simulated GPUs]
    RT
    H
    M[mid, tail-a · L40S]
    B[tail-b · A100]
    Q[Kueue · 2 L40S for batch]
    PR[(Prometheus)]
  end
  PR --> OB[tokengrid observe] --> E2E[lab/e2e.sh]
  IP -. stepped rate .-> M
  M -. stage reports .-> CV[tokengrid curve]
```

### What the lab has shown

| Check | Result |
|---|---|
| Stage 0 against a lab built as 25% cold, 25% unallocated, 50% serving | Reported 26 / 29 / 41, and named both idle models |
| Azure trace through the llm-d router | 19,366 of 19,366 requests succeeded, spread evenly over three replicas |
| Stage 1 on a simulator configured to saturate near 296 tokens/s (L40S) and 606 (A100) | Measured 293 and 580; capacity at a 1 s first-token target: 2.2 and 4.4 requests/s |

| Stage 2 on the lab after the trace replay | `hot`: 3 → 4 GPUs (trace peak 1,334 tokens/s against 487 per GPU, 20% headroom); idle model left alone because it has no curve |

| Stage 3 with an impossible latency target | Change applied, verification failed, replicas restored, later changes not attempted |
| Stage 3 with the real target | Idle model scaled to zero and verified; an entry whose pods had changed was skipped as stale |

| Capacity agent on the lab (live, 2 turns, 5,298 tokens) | Proposed 30% headroom so two `hot` replicas keep one-failure cover, and asked to measure the one model with no curve |

Known gap the lab exposed: load-test traffic is counted as demand. Sweeps must
run on replicas taken out of the serving pool, or their window excluded.

The lab checks plumbing, labels, integration and method. Its latencies are
configured, not measured, so it says nothing about real GPU performance.

## The agent

```mermaid
flowchart LR
  E[(Evidence<br/>report, curves)] -->|read-only tools| AG[Capacity agent<br/>Claude]
  AG -->|submit_proposal| CK{Deterministic check<br/>range, known names}
  CK -->|rejected with reason| AG
  CK -->|accepted| PR[Proposal + advice file]
  PR --> H[Person approves] --> AP[tokengrid apply<br/>verify, roll back]
```

The agent has no write tool. Cluster labels reach it as tool output and are
treated as data. Each run has a turn ceiling and a token ceiling (default 8 and
150,000). It needs Claude API credentials:

```sh
ant auth login   # or set ANTHROPIC_API_KEY, ant CLI: https://platform.claude.com/docs/en/cli-sdks-libraries/cli/quickstart
```

The default model, Claude Opus 5.6, requires 30-day data retention on the account.

## Against a real cluster

Stage 0 is read-only: four Prometheus range queries.

```sh
cargo run -- prom --url http://prometheus:9090 --hours 168 --ttft 1.0
```

It expects the NVIDIA DCGM exporter and vLLM metrics. Label names vary between
installs; the joins are in [crates/tokengrid/src/prom.rs](crates/tokengrid/src/prom.rs).

## Repository

| Path | Holds |
|---|---|
| [crates/tokengrid](crates/tokengrid) | Stage 0 observer and stage 1 curve fitter (Rust) |
| [lab/](lab/) | Local cluster, trace replay, load sweep, end-to-end check |
| [docs/DESIGN.md](docs/DESIGN.md) | Rules, adapters, stack, stages and gates |
| [docs/index.html](docs/index.html) | The project site: start steps and the design in diagrams |
| [docs/adr/](docs/adr/) | Decision records |
| [research/killtests/](research/killtests/) | Earlier Python prototypes: failure-aware planning, safe fill, commitment audit |

## Development

```sh
cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked
cargo deny check
```

Rust 2024, `unsafe` forbidden, no `unwrap` outside tests. CI runs the above plus
the lab end-to-end check, which covers stages 0, 2 and 3 on a real llm-d stack.

## Built on

llm-d (router, inference simulator), Kueue, inference-perf, Gateway API Inference
Extension, the Run:ai fake GPU operator, and the Azure public LLM inference trace.

## Licence

Apache-2.0
