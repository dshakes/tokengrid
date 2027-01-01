<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-wordmark-dark.svg">
    <img src="docs/assets/logo-wordmark-light.svg" alt="tokengrid" width="280">
  </picture>
</p>

<a href="https://dshakes.github.io/tokengrid/">
  <img src="docs/assets/hero.svg" alt="Tokengrid: stop paying for idle GPUs. A recorded lab run: given the goal to free GPUs for batch work safely, the agent slept an idle model, removed a spare replica and handed two A100s to batch. Three of three changes verified; p95 first-token latency 0.25 s against a 1.0 s target." width="100%">
</a>

<p align="center">
  <a href="https://dshakes.github.io/tokengrid/"><b>Live site</b></a> ·
  <a href="https://dshakes.github.io/tokengrid/docs.html"><b>Docs</b></a> ·
  <a href="https://dshakes.github.io/tokengrid/architecture.html"><b>Architecture</b></a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#status">Status</a>
</p>

<p align="center">
  <a href="https://github.com/dshakes/tokengrid/actions/workflows/ci.yml"><img src="https://github.com/dshakes/tokengrid/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/licence-Apache--2.0-blue" alt="Apache-2.0">
  <img src="https://img.shields.io/badge/rust-2024-orange" alt="Rust 2024">
  <img src="https://img.shields.io/badge/status-pre--alpha-lightgrey" alt="pre-alpha">
</p>

# Tokengrid

**Stop paying for idle GPUs.** Tokengrid finds the GPU-hours your inference fleet reserves and never uses, then gets them back: it sleeps idle models, trims spare replicas and hands the freed GPUs to batch. Every change is checked against your latency target and undone if it misses.

It is one open-source Rust binary. It is never in the request path: if Tokengrid stops, your stack keeps serving on the last settings it was given.

## The problem

Five systems run your inference. Each does its own job well, and none of them sees the whole fleet.

| System | Decides | Cannot see |
|---|---|---|
| Gateway (LiteLLM) | which route gets this request | which cluster serves a token cheapest right now |
| Router (llm-d) | which pod gets this request | whether half those pods should exist |
| Autoscaler (HPA, KEDA) | how many replicas, from one metric | what a replica can really serve, or what other models need |
| Model servers (vLLM, Dynamo) | nothing: they run the count they are given | the burst that is due in twenty minutes |
| Batch queue (Kueue) | which job is admitted, inside a quota | the GPUs serving is not using |

So GPUs sit reserved and idle while every dashboard is green. In our lab, **75% of reserved GPU-hours did no work** with all five systems healthy. One read-only command shows the same split for your fleet:

```sh
tokengrid prom --url http://prometheus:9090 --hours 24
```

## What Tokengrid does

1. **Measures.** It load-tests each model on each GPU type, so it knows what one replica can serve inside your latency target. Nothing is sized on a guess.
2. **Decides.** It makes one plan for the fleet: replicas, what sleeps, which cluster, what batch gets. The plan is replayed against real traffic and refused if it would serve worse than today.
3. **Acts, carefully.** It writes one change at a time into the systems you already run, waits, reads p95 first-token latency, and rolls back on a miss.

You can run it as a plain controller, or give an agent a goal in one sentence. The agent can only ask; a gate written in ordinary code decides what is allowed.

<p align="center"><img src="docs/assets/demo.gif" alt="Terminal replay of a recorded lab run: the operator agent is given a goal, plans, makes three verified changes and reports" width="860"></p>

<sub>Recorded against the local lab. The agent's words and tool calls are as it produced them, wrapped to fit; tool results are condensed.</sub>

## What recorded runs showed

| | |
|---|---|
| **3 of 3 changes verified** | Given one sentence, the operator agent slept an idle model, removed a spare replica and handed **2** A100s to batch. p95 first-token latency afterwards: **0.25 s** against a 1.0 s target. Lab, simulated GPUs. |
| **Asleep 30 of 55 minutes** | A model used one minute in forty was slept, woken ahead of its next burst and slept again. **0 of 5** requests failed. Lab soak. |
| **$1.53 → $1.01 an hour** | Real vLLM on an A10G and a T4 on AWS, read through the real DCGM exporter: 4,241 against 875 tokens/s. Placement moved the model to the A10G. |
| **One failure stops everything** | With the destination cluster cordoned, the fleet agent's first change was rolled back and it was refused any further change. Both clusters ended as they began. |
| **It broke 25 times** | Running it against clusters, soaks and real GPUs, and one outside audit, found 25 faults that unit tests had passed. [Each one, with its fix](https://dshakes.github.io/tokengrid/#broke). |

Each row is a run you can [step through on the site](https://dshakes.github.io/tokengrid/) and repeat with a script in [`lab/`](lab/). The source numbers are in [`docs/data/`](docs/data/).

## Quick start

One command. No flags, no config file, nothing to fill in.

```sh
curl -fsSL https://raw.githubusercontent.com/dshakes/tokengrid/main/install.sh | sh
tokengrid start
```

`start` finds your Prometheus and your model servers, connects itself, checks what it needs, and shows you how much of the fleet is idle. Then it stays and answers questions in plain words. It changes nothing.

```text
Found Prometheus: service prometheus in namespace lab. Connected at http://127.0.0.1:65287.
Found 7 model server(s) in namespace lab.

1. Checking what Tokengrid needs

[ok  ] Prometheus answers
[ok  ] GPU metrics: series from `avg_over_time(DCGM_FI_DEV_GPU_UTIL[5m]) or avg_over_time(DCGM_FI_DEV_GPU_UTIL_RATIO[5m]) * 100`
[ok  ] model server metrics (vLLM)
[ok  ] first-token histogram has a 1.0s bucket
[ok  ] can read Deployments in namespace lab (needed for apply)
[ok  ] Claude API credentials in the environment (needed for --agent)

2. What is running (last hour)

  model                       GPU type                   GPUs  capacity
  lab/hot                     NVIDIA-A100-SXM4-40GB         3  not measured
  lab/mid                     NVIDIA-L40S                   1  not measured
  lab/tail-a                  NVIDIA-L40S                   1  not measured
  lab/xc                      NVIDIA-L40S                   1  not measured

  49% of the 8.8 reserved GPU-hours in the last hour did no work.
```

<sub>Unedited, from a run against the local lab; it goes on to print your next commands, and in a terminal with Claude credentials it then takes questions. A failed check names the fix: `[FAIL] model server metrics -> have Prometheus scrape each vLLM pod`, and `tokengrid onboard` writes that scrape configuration for you to review.</sub>

**What you need**

| | |
|---|---|
| `kubectl` pointing at the cluster | Read access is enough. `start` uses it to find and reach Prometheus. |
| Prometheus in the cluster | Scraping GPU metrics (NVIDIA DCGM exporter, or AMD's with `--gpu-vendor amd`) and the model servers (vLLM, or SGLang with `--model-server sglang`). If it is not, `start` says exactly what is missing. |
| Claude API credentials (optional) | Only for the questions and the agents: `ant auth login`, or set `ANTHROPIC_API_KEY`. |

**Other ways to install**

| | |
|---|---|
| From source | `cargo install --git https://github.com/dshakes/tokengrid tokengrid` |
| Homebrew | `brew tap dshakes/tokengrid https://github.com/dshakes/tokengrid && brew trust --formula dshakes/tokengrid/tokengrid && brew install tokengrid` |
| Binary download | [GitHub releases](https://github.com/dshakes/tokengrid/releases): a tarball per platform, `sha256sums.txt`, a cosign bundle for each |
| Container | `docker run --rm ghcr.io/dshakes/tokengrid:v0.0.5 --version` |
| Kubernetes | `helm install tokengrid oci://ghcr.io/dshakes/charts/tokengrid --version 0.0.5` |

<sub>Homebrew builds from source, which takes a few minutes.</sub>

**Use it from your coding agent.** Tokengrid is an MCP server: one line gives Claude Code, Cursor or Codex your fleet as read-only tools (`fleet_report`, `replica_advice`, `latency`, `recent_changes`). It finds your Prometheus itself.

```sh
claude mcp add tokengrid -- tokengrid mcp
```

Then ask in your own words: "which of my models hold GPUs and serve nothing?" [Cursor and Codex set-up](https://dshakes.github.io/tokengrid/docs.html#agents).

**Or have the agent do the whole first run.** Paste this into Claude Code, Cursor or Codex:

```text
Install Tokengrid (https://github.com/dshakes/tokengrid#quick-start) and run
`tokengrid start` against my current kubectl context. It is read-only. If a check fails, fix what it
names and run it again; show me any change to the cluster before you make it. Never pass --approve.
Finish by telling me what share of my GPU-hours is idle and the first command you would run.
```

**No cluster? Run everything on a laptop.** A kind cluster with simulated GPUs, the llm-d router, Kueue, a LiteLLM gateway and Prometheus. Needs Docker, kind, kubectl, helm and `uv`.

```sh
git clone https://github.com/dshakes/tokengrid && cd tokengrid
lab/up.sh && KUBECONFIG=lab/.kubeconfig cargo run --release -- start
```

**Then give it a goal.** Leave off `--approve` to watch it plan without changing anything.

```sh
tokengrid --curves curves/ operate "Free as many GPUs for batch work as is safe." \
  --namespace <your models> --prom http://127.0.0.1:9090 --approve
```

**Or keep it running in the cluster, proposing only.** The chart gives it the least access it can work with: it cannot delete, create pods or read Secrets.

```sh
helm -n <your models> install tokengrid oci://ghcr.io/dshakes/charts/tokengrid --version 0.0.5 \
  --set prometheus=http://prometheus:9090
```

Nothing changes a cluster without `--approve`. [Every command and every option](https://dshakes.github.io/tokengrid/docs.html#path).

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
| Observe | Where reserved GPU-hours go, one or several clusters; NVIDIA by default, an AMD preset, or your own GPU query; vLLM metrics by default, an SGLang preset | lab, CI; real A10G and T4 on AWS through the real DCGM exporter; the AMD preset read AMD's own exporter (v1.5.4, built from source in its mock mode, eight GPUs) through Prometheus and reported reserved GPU-hours by card model, where the default names saw none; it has not met AMD hardware; the SGLang preset ran against SGLang 1.0.1 on EKS with two T4 nodes: start found it, the report showed one of two replicas spare, and the spare was removed and verified against live first-token latency (lab/aws/sglang-fleet.yaml, output in lab/aws/results/sglang-eks.txt); also on one bare GPU host (lab/sglang-check.sh) | AMD on real hardware; presets for Intel |
| Measure | Capacity curve per model and GPU type | lab; real vLLM on an A10G and a T4 on AWS; Qwen2.5 7B on one A10G and as one replica across two A10Gs | Models that need more than one node |
| Advise | Replicas from forecast demand, with the season and the safety margin learned from each model's own history; replay; backtest | lab, CI; the learned forecast on synthetic series, and in a five-hour lab run where the season was learned and not given: the model slept 29 of 55 minutes, none of its 5 requests failed, and after its traffic stopped it was not woken again; a backtest on Microsoft's public Azure LLM traces (a week each of a conversation and a code service, 44 million requests): sized five minutes ahead it was short in 1 of 2,303 steps on one and none on the other, using 81% and 77% of the GPU-hours of sizing once for the peak, while a fixed daily season was short in 2 and none, using 74% and 58%, so on this traffic the learned policy was the more cautious and the more expensive | The forecast driving a live production fleet |
| Act on GPUs | Replicas, sleep and wake, Kueue quota, llm-d scorer weights, Dynamo service replicas, HPA and KEDA bounds; a fast path between cycles for queues and wake-on-request; verify and roll back | lab, CI; Dynamo against the real 1.4.2 operator with its mocker engine; the fast path, an HPA floor and a KEDA 2.21.2 floor live in the lab; sleep, wake and a rollback on real GPUs on AWS; a Dynamo vLLM worker scaled 1 to 2 on real GPUs; a two-GPU replica scaled 1 to 2 | Dynamo's disaggregated prefill and decode on GPUs |
| Providers | Cheapest-first split, applied to a LiteLLM gateway or to any Gateway API HTTPRoute; requests, failures and tokens per provider from the gateway's metrics; what Anthropic and OpenAI billed, beside the estimate | lab, CI; HTTPRoute weights applied and rolled back in the lab; with Envoy Gateway serving the route, the GPUs answered 60%, 79% and 19% of 400 requests at weights of 60, 80 and 20; billing totals against a local stand-in only; the real Anthropic cost endpoint was reached and refused an ordinary key with a clear error that did not carry the key | A billed total from the real provider APIs: it needs an Anthropic or OpenAI admin key |
| Global | Least-cost placement across clusters and GPU types: an integer program that starts from the greedy answer and reports whether its result is proven, within a stated bound, or the greedy fallback; optional cover for losing a cluster; what to reserve | lab with two clusters: measured, placed, applied, traffic moved; the published v0.0.1 chart and image run as an in-cluster hub that applied a cover plan across both; solve time on synthetic fleets from 106 to 65,461 GPUs: an answer in 10 seconds or less at every size, but the optimum was proven on none of them (two came back within 17% and 7% of it, the rest fell back to greedy) | A proven optimum on fleets where the same model runs on the same GPU type in several clusters |
| Agent | Operates toward a goal in one cluster or across several, one gated and verified change at a time; investigates a rollback without being able to change anything; reads its earlier runs; can run your load test; answers questions | lab, live runs: a rollback, an 8-hour continuous run in the cluster (32 cycles, 5 verified changes following demand that was tripled and restored four times, no restarts), its own load test, a run from inside the cluster, one run that moved a model across two clusters, and an investigation of a real rollback; the gate in unit tests; one run on real GPUs on AWS; a forced fleet halt across two clusters; its load test run as a Job in the cluster | Continuous mode run for days; the 8-hour run used about a million model tokens, one cycle every 15 minutes |
| Deploy | Non-root image pinned by digest, Helm chart, least-privilege RBAC, runs as a controller in the cluster | lab: controller and the agent both ran from the chart with approval; image build and chart checks in CI; v0.0.5 published as a GitHub release with binaries for Linux and macOS on x86_64 and arm64, checksums and a cosign bundle for each; image and chart published to ghcr.io with an SBOM and build provenance, both signed, cosign verify passes for each; the install script was run on macOS and in a clean Debian container and refuses a tampered download; the Homebrew formula installed 0.0.5 on macOS arm64 and its test passes; the image runs on x86_64 and arm64, and the chart installed from the registry ran in the arm64 lab | Nothing in this row is unverified: the published Intel macOS binary is built and run on an Intel runner in the release workflow |
| Records | Hash-chained journal, on disk or replicated on NATS JetStream; OpenTelemetry traces; MCP server | lab; the replicated journal on three NATS servers with one deleted mid-run; over TLS with a token and a private certificate authority it recorded and read back, and was refused with no token, a wrong token, or an untrusted authority; on a NATS server in operator mode it recorded and read back with an issued credentials file, and was refused with none and with one from another operator; the MCP server answered a full protocol session, and Cursor's command line connected with the documented config and listed its four tools (no model-driven call was made through Cursor); Codex called its latency and fleet_report tools against the lab and reported the numbers | Nothing in this row is unverified |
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
