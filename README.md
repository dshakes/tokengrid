<a href="https://dshakes.github.io/tokengrid/">
  <img src="docs/assets/overview.svg" alt="Tokengrid, the decision plane for LLM inference. Requests go from apps through the gateway and router to the model servers. Tokengrid sits above that path: it reads metrics and writes route weights, scorer weights, replicas, autoscaler bounds and batch quota. No request passes through it." width="100%">
</a>

# Tokengrid

**The decision plane for LLM inference.** Tokengrid measures your GPU fleet, decides what runs where, and drives llm-d, Kueue, NVIDIA Dynamo, HPA and KEDA, and your gateway to do it. It owns no request path: if Tokengrid stops, the last plan keeps serving. Every write is verified, reversible and journaled, and agents act only through a gate.

<p>
  <a href="https://dshakes.github.io/tokengrid/"><b>Site: step through recorded runs</b></a> ·
  <a href="https://dshakes.github.io/tokengrid/docs.html"><b>Docs</b></a> ·
  <a href="https://dshakes.github.io/tokengrid/architecture.html"><b>Architecture</b></a> ·
  <a href="docs/DESIGN.md">Design</a> ·
  <a href="docs/adr">Decision records</a> ·
  <a href="#status">Status</a>
</p>

<p>
  <a href="https://github.com/dshakes/tokengrid/actions/workflows/ci.yml"><img src="https://github.com/dshakes/tokengrid/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/licence-Apache--2.0-blue" alt="Apache-2.0">
  <img src="https://img.shields.io/badge/rust-2024-orange" alt="Rust 2024">
  <img src="https://img.shields.io/badge/status-pre--alpha-lightgrey" alt="pre-alpha">
</p>

## What recorded runs showed

| | |
|---|---|
| **3 of 3 changes verified** | Given one sentence, the operator agent slept an idle model, removed a spare replica and handed **2** A100s to batch. p95 first-token latency afterwards: **0.25 s** against a 1.0 s target. Lab, simulated GPUs. |
| **Asleep 30 of 55 minutes** | A model used one minute in forty was slept, woken ahead of its next burst and slept again. **0 of 5** requests failed. Lab soak. |
| **4,241 against 875 tokens/s** | Real vLLM on an A10G and a T4 on AWS, read through the real DCGM exporter. Placement moved the model to the A10G: **$1.53 → $1.01** an hour. |
| **One rollback stops everything** | With the destination cluster cordoned, the fleet agent's first change was rolled back and it was refused any further change. Both clusters ended as they began. |

Each row is a run you can [step through on the site](https://dshakes.github.io/tokengrid/) and repeat with a script in [`lab/`](lab/). The source numbers are in [`docs/data/`](docs/data/).

<p align="center"><img src="docs/assets/demo.gif" alt="Terminal replay of a recorded lab run: the operator agent is given a goal, plans, makes three verified changes and reports" width="860"></p>

<sub>Recorded against the local lab. The agent's words and tool calls are as it produced them, wrapped to fit; tool results are condensed.</sub>

## Quick start

**Read-only, against your Prometheus (two minutes).** Needs a Rust toolchain, and a Prometheus that scrapes the NVIDIA DCGM exporter and vLLM. `doctor` says exactly what is missing.

```sh
cargo install --git https://github.com/dshakes/tokengrid tokengrid
tokengrid doctor --url http://prometheus:9090 --namespace <your models>
tokengrid prom   --url http://prometheus:9090 --hours 24     # where the reserved GPU-hours went
```

**Everything, on your laptop, no GPUs.** A kind cluster with simulated GPUs, the llm-d router, Kueue, a LiteLLM gateway and Prometheus. Needs Docker, kind, kubectl, helm and `uv`.

```sh
git clone https://github.com/dshakes/tokengrid && cd tokengrid
lab/up.sh
kubectl -n lab port-forward deploy/prometheus 19090:9090 &
cargo run --release -- start --url http://127.0.0.1:19090 --namespace lab   # checks itself, prints your next commands
```

**In your cluster, proposing only.** The chart gives it the least access it can work with: it cannot delete, create pods or read Secrets.

```sh
helm -n <your models> install tokengrid oci://ghcr.io/dshakes/charts/tokengrid --version 0.0.2 \
  --set prometheus=http://prometheus:9090
```

**Give an agent a goal.** Leave off `--approve` to watch it plan without changing anything.

```sh
ant auth login   # or set ANTHROPIC_API_KEY, ant CLI: https://platform.claude.com/docs/en/cli-sdks-libraries/cli/quickstart
tokengrid --curves curves/ operate "Free as many GPUs for batch work as is safe." \
  --namespace <your models> --prom http://prometheus:9090 --approve
```

Nothing changes a cluster without `--approve`. [The full path, every command and every option](https://dshakes.github.io/tokengrid/docs.html#path).

## What it drives

Tokengrid writes to systems you already run, through one adapter each. It replaces none of them.

| System | What Tokengrid reads | What it writes |
|---|---|---|
| Prometheus | GPU use (NVIDIA DCGM exporter), tokens and first-token latency (vLLM), requests per route (gateway) | Nothing |
| Model servers | Live replicas of each Deployment | Replicas; zero is sleep |
| HPA and KEDA | The autoscaler's bounds | The floor and the ceiling; the autoscaler reacts between them |
| Kueue | A ClusterQueue's quota per GPU flavour | The quota: raised after serving frees GPUs, lowered before it takes them back |
| llm-d router | The endpoint picker's configuration | One scorer weight |
| NVIDIA Dynamo | A DynamoGraphDeployment | Replicas of one service in the graph |
| LiteLLM gateway | The route list | Integer weights per route: providers, or clusters |

The loop is Observe → Measure → Decide → Act, every five minutes, with a fast path between cycles that only adds capacity. [How each stage works](https://dshakes.github.io/tokengrid/#how).

## How safety works

An agent can only ask. Code decides whether each change is allowed, and checks the result.

| The gate | |
|---|---|
| Where a change may come from | A plan the planner computed, refused if replay shows it serving demand worse than today, or a range you passed with `--allow target=min..max` |
| In what order | Across clusters, the plan's order: a step is refused while an earlier one is unapplied |
| How many | `--max-changes` per run (default 4) |
| What happens to it | Applied, verified against your latency target, rolled back on a miss |
| After a rollback | No more changes in that run; with `--every`, dry runs only until you restart it |
| Without `--approve` | Every change is a dry run, and the agent is told so |

Every proposal and result is appended to a hash-chained journal (`tokengrid journal journal.jsonl` verifies it). A second, read-only agent explains a rollback and can change nothing (`tokengrid investigate`). Decisions and their reasons: [ADR 0002](docs/adr/0002-the-agent-acts-through-a-gate.md), [0004](docs/adr/0004-one-agent-run-may-write-to-several-clusters.md), [0005](docs/adr/0005-a-fast-path-between-cycles.md), [0006](docs/adr/0006-the-agent-may-run-a-measurement-job.md). [Trust boundaries, drawn](https://dshakes.github.io/tokengrid/architecture.html#trust).

## Status

Pre-alpha. "Lab" means it ran end to end on local clusters with **simulated GPUs**. One run has been made on real GPUs: an A10G and a T4 on AWS with real vLLM and the real DCGM exporter, about 75 minutes, one small model. The lab checks the method and the plumbing; that run checks they hold on real hardware once. It is not a performance study.

<!-- status:start (generated from docs/data/status.json by docs/data/bundle.py) -->
| Piece | Today | Checked in | Not yet |
|---|---|---|---|
| Observe | Where reserved GPU-hours go, one or several clusters; NVIDIA by default, an AMD preset, or your own GPU query | lab, CI; real A10G and T4 on AWS through the real DCGM exporter; the AMD preset is built from the exporter's documentation and has not met hardware | AMD on real hardware; presets for Intel |
| Measure | Capacity curve per model and GPU type | lab; real vLLM on an A10G and a T4 on AWS; Qwen2.5 7B on one A10G and as one replica across two A10Gs | Models that need more than one node |
| Advise | Replicas from forecast demand, with the season and the safety margin learned from each model's own history; replay; backtest | lab, CI; the learned forecast on synthetic series | The learned forecast on production traffic |
| Act on GPUs | Replicas, sleep and wake, Kueue quota, llm-d scorer weights, Dynamo service replicas, HPA and KEDA bounds; a fast path between cycles for queues and wake-on-request; verify and roll back | lab, CI; Dynamo against the real 1.4.2 operator with its mocker engine; the fast path, an HPA floor and a KEDA 2.21.2 floor live in the lab; sleep, wake and a rollback on real GPUs on AWS; a Dynamo vLLM worker scaled 1 to 2 on real GPUs; a two-GPU replica scaled 1 to 2 | Dynamo's disaggregated prefill and decode on GPUs |
| Providers | Cheapest-first split, applied to a LiteLLM gateway or to any Gateway API HTTPRoute; requests, failures and tokens per provider from the gateway's metrics; what Anthropic and OpenAI billed, beside the estimate | lab, CI; HTTPRoute weights applied and rolled back in the lab, with no gateway behind the route; billing against a local stand-in only | Billing checked against the real provider APIs; traffic shown following HTTPRoute weights |
| Global | Exact placement across clusters and GPU types (an integer program, greedy as the fallback), with optional cover for losing a cluster; what to reserve | lab with two clusters: measured, placed, applied, traffic moved; the published v0.0.1 chart and image run as an in-cluster hub that applied a cover plan across both | Solve time on a large fleet |
| Agent | Operates toward a goal in one cluster or across several, one gated and verified change at a time; investigates a rollback without being able to change anything; reads its earlier runs; can run your load test; answers questions | lab, live runs: a rollback, a two-cycle continuous run, its own load test, a run from inside the cluster, one run that moved a model across two clusters, and an investigation of a real rollback; the gate in unit tests; one run on real GPUs on AWS; a forced fleet halt across two clusters; its load test run as a Job in the cluster | Continuous mode run for days |
| Deploy | Non-root image pinned by digest, Helm chart, least-privilege RBAC, runs as a controller in the cluster | lab: controller and the agent both ran from the chart with approval; image build and chart checks in CI; image and chart v0.0.2 published to ghcr.io with an SBOM and build provenance, both signed; cosign verify passes for each; the published v0.0.1 chart installed in the lab | The v0.0.2 chart was rendered from the registry, not installed in a cluster |
| Records | Hash-chained journal, on disk or replicated on NATS JetStream; OpenTelemetry traces; MCP server | lab; the replicated journal on three NATS servers with one deleted mid-run | The replicated journal with NATS credentials and TLS |
<!-- status:end -->

Known limits, plainly: a first-ever burst is a surprise to the forecast, and a period shorter than about half an hour never sleeps; lowering a Kueue quota does not evict jobs already admitted; the fast path only adds capacity, and requests that arrive while a model wakes still fail or wait at your gateway; the forecast learns only from traffic that was served, so a model that sleeps needs a `--wake-on` signal from its gateway. Provider billing has only met a local stand-in for the real APIs, and the AMD GPU preset has not met hardware. The "Not yet" column above is the rest.

## Go further

| | |
|---|---|
| [Site](https://dshakes.github.io/tokengrid/) | Recorded runs you can step through: the loop, the gate, two clusters, the soak |
| [Docs](https://dshakes.github.io/tokengrid/docs.html) | Getting started, every command and option, targets, forecasts, clusters, the chart, [what each lab script proves](https://dshakes.github.io/tokengrid/docs.html#lab) |
| [Architecture](https://dshakes.github.io/tokengrid/architecture.html) | Components, one run message by message, the life of a change, trust boundaries, RBAC, failure behaviour |
| [docs/DESIGN.md](docs/DESIGN.md) | Rules, adapters, stack, stages and gates |
| [docs/adr](docs/adr) | Why each load-bearing decision was taken |

## Repository

| Path | Holds |
|---|---|
| [crates/tokengrid](crates/tokengrid) | The `tokengrid` command and library (Rust) |
| [deploy/](deploy/) | Helm chart and the plain manifest rendered from it, least-privilege RBAC; `Dockerfile` at the root |
| [lab/](lab/) | Local clusters, gateway and providers, trace replay, load sweep, end-to-end check, two-cluster, soak and rollback drills, and the AWS run |
| [docs/](docs/) | The site, its recorded data (`data/`) and artwork |
| [research/killtests/](research/killtests/) | Earlier Python prototypes |

```sh
cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked
cargo deny check
```

Rust 2024, `unsafe` forbidden, no `unwrap` outside tests.

## Built on

llm-d (router, inference simulator), Kueue, LiteLLM, NVIDIA Dynamo (operator and mocker engine), inference-perf, Gateway API Inference Extension, the Run:ai fake GPU operator, and the Azure public LLM inference trace.

## Licence

Apache-2.0
