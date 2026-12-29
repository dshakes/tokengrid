# Tokengrid

A decision plane for LLM inference. It keeps one measured model of capacity,
quality and cost, decides what runs where across reserved GPUs and providers,
and drives llm-d, Kueue, Dynamo and gateways to carry it out.

**Requests never pass through it.** If Tokengrid stops, the last plan keeps running.

> Status: pre-alpha. Every stage has a first cut that runs against a simulated
> cluster and is checked end to end in CI. Nothing here has run on real GPUs yet.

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

```mermaid
flowchart LR
  S0[0 Observe<br/>where GPU-hours go] --> S1[1 Measure<br/>capacity curves]
  S1 --> S2[2 Advise<br/>replicas · replay]
  S2 --> S3[3 Act on GPUs<br/>replicas · Kueue quota]
  S3 --> S4[4 Providers<br/>gateway weights]
  S4 --> S5[5 Global<br/>clusters · what to reserve]
  AG([agent · MCP]) -. proposes .-> S2
  J[(journal)] -. records .- S3
  J -. records .- S4
```

| Stage | Built and checked in the lab | Not built |
|---|---|---|
| 0 Observe | Where reserved GPU-hours go: unallocated, cold model, spare, light, working. One or several clusters | Per-cluster breakdown |
| 1 Measure | Capacity curve per model and GPU type from a stepped load test; the test window can be excluded from demand | Measuring on replicas outside the serving pool |
| 2 Advise | Replica counts per model and GPU type; replay of a proposal against a different window, as a gate | Moves between GPU types; llm-d's simulator as the twin; forecasting |
| 3 Act on GPUs | One change at a time: verify, roll back on a miss, skip stale entries. Deployment replicas and Kueue batch quotas | llm-d scorer weights, wake on demand, batch pacing, Dynamo |
| 4 Providers | Cheapest-first split across routes within limits; weights applied to a LiteLLM gateway with verify and rollback | Reading usage and errors from the gateway (LiteLLM's metrics are enterprise-only), other gateways |
| 5 Global | Reservation advice per GPU type from prices and observed need; fleet report across clusters | Decisions that move work between clusters; hub and site controllers |
| Agents | Capacity agent on the Claude API (proposes only, hard ceilings); read-only MCP server for any agent | Agents that run measurements; traces |
| Audit | Hash-chained journal of every plan and apply | Replicated event log |

See [docs/DESIGN.md](docs/DESIGN.md) for the rules every stage follows.

## Start here

```sh
tokengrid doctor --url http://prometheus:9090 --namespace my-models
```

`doctor` checks each thing Tokengrid needs, says how to fix what is missing, and
prints the next command. It changes nothing.

## Try it (no GPUs needed)

Needs Docker, kind, kubectl, helm, a Rust toolchain and `uv`. Port-forward the
lab's Prometheus first: `kubectl -n lab port-forward deploy/prometheus 19090:9090`.

```sh
lab/up.sh        # kind + simulated A100/L40S GPUs + llm-d router + vLLM simulator + Kueue + LiteLLM + Prometheus
lab/e2e.sh       # every stage, asserted against the lab's known layout
lab/replay.sh    # the public Azure LLM trace through the llm-d router (1 hour)
lab/up.sh down
```

| Step | Command (after `alias tg="cargo run --release --"` and `P=http://127.0.0.1:19090`) |
|---|---|
| Observe | `tg prom --url $P --hours 1` |
| Measure | `lab/sweep.sh mid` then `tg curve lab/.cache/sweep/mid --model lab/mid --gpu-type NVIDIA-L40S > lab/.cache/curves/mid.json` |
| Advise | `tg --advise lab/.cache/curves --exclude-window "$(cat lab/.cache/sweep/mid/window)" prom --url $P --hours 1 > advice.json` |
| Ask the agent | `tg --advise lab/.cache/curves --agent prom --url $P --hours 1` |
| Replay | `tg --replay advice.json prom --url $P --hours 24` (exit 4: the proposal makes a model worse) |
| Apply | `tg apply advice.json --namespace lab --prom $P --batch-quota batch/a100=NVIDIA-A100-SXM4-40GB --journal journal.jsonl --approve` |
| Route | `tg route lab/routes.json --demand-tpm 2400 --gateway gateway --namespace lab --prom $P --journal journal.jsonl --approve` |
| Reserve | `tg --buy lab/prices.example.json --curves lab/.cache/curves prom --url $P --hours 24` |
| Audit | `tg journal journal.jsonl` |

`apply` and `route` print the plan and change nothing without `--approve`.

```mermaid
flowchart LR
  subgraph Lab[kind cluster, simulated GPUs]
    RT[llm-d router] --> H[hot ×3 · A100]
    M[mid, tail-a · L40S]
    B[tail-b · A100]
    Q[Kueue · batch quota]
    GW[LiteLLM gateway] --> PA[provider-a] & PB[provider-b]
    PR[(Prometheus)]
  end
  TR[Azure public trace] --> RT
  PR --> TG[tokengrid]
  TG -->|replicas| B
  TG -->|quota| Q
  TG -->|weights| GW
```

### What the lab has shown

| Check | Result |
|---|---|
| Observe, lab built as 25% cold, 25% unallocated, 50% serving | Reported 26 / 29 / 41, and named both idle models |
| Azure trace through the llm-d router | 19,366 of 19,366 requests succeeded |
| Measure, simulators set to saturate near 296 tokens/s (L40S) and 606 (A100) | Measured 293 and 580 |
| Apply with an impossible latency target | Applied, failed verification, restored; later changes not attempted |
| Apply with Kueue quotas | Two idle models slept, batch quotas rose by the freed GPUs, and a batch job that had been waiting was admitted |
| Replay over 3 hours of a proposal sized on 15 minutes | Flagged the proposal to sleep a model that had traffic earlier in the window |
| Route, two stand-in providers at 50/50, one five times the price | All traffic moved to the cheaper one: 16 and 16 requests a minute before, 47 and 0 after |
| Capacity agent, one live run (2 turns, 5,298 tokens) | Chose 30% headroom to keep one-failure cover; asked to measure the one model with no curve |
| MCP server | Lists both tools, returns the live report, rejects an out-of-range input |

The lab checks plumbing, labels, integration and method. Its latencies are
configured, not measured, so it says nothing about real GPU performance. The
route check verifies against the stand-in providers' own metrics, which real
providers do not expose.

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

Any other agent can read the same two views over the Model Context Protocol:

```sh
tokengrid mcp --url http://prometheus:9090 --curves ./curves   # stdio server: fleet_report, replica_advice
```

## Against a real cluster

Everything except `apply --approve` and `route --approve` is read-only. Stage 0 is four Prometheus range queries.

```sh
cargo run -- prom --url http://prometheus:9090 --hours 168 --ttft 1.0
```

It expects the NVIDIA DCGM exporter and vLLM metrics. Label names vary between
installs; the joins are in [crates/tokengrid/src/prom.rs](crates/tokengrid/src/prom.rs).

## Repository

| Path | Holds |
|---|---|
| [crates/tokengrid](crates/tokengrid) | The `tokengrid` command and library (Rust) |
| [lab/](lab/) | Local cluster, gateway and providers, trace replay, load sweep, end-to-end check |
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
the lab end-to-end check, which covers every stage on a real llm-d, Kueue and LiteLLM stack.

## Built on

llm-d (router, inference simulator), Kueue, LiteLLM, inference-perf, Gateway API Inference
Extension, the Run:ai fake GPU operator, and the Azure public LLM inference trace.

## Licence

Apache-2.0
