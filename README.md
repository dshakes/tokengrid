<a href="https://dshakes.github.io/tokengrid/">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-dark.svg">
    <img src="docs/assets/hero-light.svg" alt="Tokengrid: the decision plane for LLM inference" width="100%">
  </picture>
</a>

<p align="center">
  <a href="https://dshakes.github.io/tokengrid/"><b>Site: step through a recorded run</b></a> ·
  <a href="https://dshakes.github.io/tokengrid/docs.html"><b>Docs</b></a> ·
  <a href="https://dshakes.github.io/tokengrid/architecture.html"><b>Architecture</b></a> ·
  <a href="#try-it-no-gpus-needed">Try it</a> ·
  <a href="docs/DESIGN.md">Design</a> ·
  <a href="#what-is-real-today">Status</a>
</p>

<p align="center">
  <a href="https://github.com/dshakes/tokengrid/actions/workflows/ci.yml"><img src="https://github.com/dshakes/tokengrid/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/licence-Apache--2.0-blue" alt="Apache-2.0">
  <img src="https://img.shields.io/badge/rust-2024-orange" alt="Rust 2024">
  <img src="https://img.shields.io/badge/status-pre--alpha-lightgrey" alt="pre-alpha">
</p>

**Tokengrid measures your GPU fleet, decides what runs where, and drives llm-d, Kueue, Dynamo and your gateway to do it.** Give it a goal in plain words: an agent plans, makes one change, checks the result and decides the next. Requests never pass through it, so if Tokengrid stops, the last plan keeps serving.

<p align="center"><img src="docs/assets/demo.gif" alt="Terminal replay of a recorded lab run: the operator agent is given a goal, plans, makes three verified changes and reports" width="860"></p>

<sub>Recorded against the local lab. The agent's words and tool calls are as it produced them, wrapped to fit; tool results are condensed. Lab-only flags are left out of the command.</sub>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/stats-dark.svg">
  <img src="docs/assets/stats-light.svg" alt="Lab results" width="100%">
</picture>

## How it works

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/how-dark.svg">
  <img src="docs/assets/how-light.svg" alt="Tokengrid observes, measures, decides and acts; your gateway, router, model servers and batch queue keep serving" width="100%">
</picture>

Grey dots are requests: they never touch Tokengrid. Blue dots are decisions. [Pick a system on the site](https://dshakes.github.io/tokengrid/#how) to see what Tokengrid reads from it, what it writes, and what happened in the lab.

## Give it a goal. It acts through a gate.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/loop-dark.svg">
  <img src="docs/assets/loop-light.svg" alt="Goal, agent, gate, apply, verify, journal; each result returns to the agent" width="100%">
</picture>

```sh
tokengrid operate "Free as many GPUs for batch work as is safe. Keep two replicas of anything that has more than one." \
  --namespace lab --prom $P --batch-quota batch/a100=NVIDIA-A100-SXM4-40GB --approve
```

The agent reads the fleet, its own earlier runs and live latency, then changes one thing at a time. Code decides whether each change is allowed:

| The gate | |
|---|---|
| Where a change may come from | A plan the planner computed, refused if replay shows it serving demand worse than today, or a range you passed with `--allow target=min..max` |
| How many | `--max-changes` per run (default 4) |
| What happens to it | Applied, verified against your latency target, rolled back on a miss |
| After a rollback | No more changes in that run; with `--every`, dry runs only until you restart it |
| Without `--approve` | Every change is a dry run, and the agent is told so |

Why the agent may write at all, and what bounds it: [ADR 0002](docs/adr/0002-the-agent-acts-through-a-gate.md).

Three more ways to use it:

```sh
# one goal across clusters: grow, move the gateway weights, shrink, each verified where it was made
tokengrid --curves curves/ operate-fleet "Serve chat where a token is cheapest" \
  --cluster east=east.kubeconfig,$P_EAST --cluster west=west.kubeconfig,$P_WEST \
  --gateway east:gw=chat --prices prices.json --namespace models --approve

# why was that rolled back? reads the journal and the pods; can change nothing
tokengrid --journal journal.jsonl investigate --namespace models --prom $P

# between five-minute cycles: add a replica when requests queue, wake on a gateway signal
tokengrid --curves curves/ run --react 15 --wake-on 'chat=<PromQL>' --namespace models --prom $P --approve
```

Where KEDA or an HPA already scales a model, give Tokengrid the bound instead of the replicas (`--target lab/hot=keda/hot/min`): it sets the floor from the forecast and the autoscaler reacts above it. Decisions: [ADR 0004](docs/adr/0004-one-agent-run-may-write-to-several-clusters.md), [ADR 0005](docs/adr/0005-a-fast-path-between-cycles.md).

<p align="center"><img src="docs/assets/fleet.gif" alt="The lab's eight GPUs before and after the agent's cycle" width="860"></p>

## Try it (no GPUs needed)

Needs Docker, kind, kubectl, helm, a Rust toolchain and `uv`.

```sh
git clone https://github.com/dshakes/tokengrid && cd tokengrid
lab/up.sh                                   # kind, simulated A100/L40S GPUs, llm-d router, Kueue, LiteLLM, Prometheus
kubectl -n lab port-forward deploy/prometheus 19090:9090 &
alias tg="cargo run --release --"; P=http://127.0.0.1:19090

tg start --url $P --namespace lab           # checks what it needs, prints your next commands
```

For the agent:

```sh
ant auth login   # or set ANTHROPIC_API_KEY, ant CLI: https://platform.claude.com/docs/en/cli-sdks-libraries/cli/quickstart
```

| You want to | Command |
|---|---|
| See where reserved GPU-hours go | `tg prom --url $P --hours 1` |
| Measure a model's capacity | `lab/sweep.sh mid`, then `tg curve lab/.cache/sweep/mid --model lab/mid --gpu-type NVIDIA-L40S > curves/mid.json` |
| Ask a question | `tg --curves curves ask "Which model wastes the most GPU time?" --url $P` |
| Get a plan | `tg --advise curves --forecast-mins 30 prom --url $P > advice.json` |
| Check the plan against history | add `--backtest` (exit 4 if it would have left demand unserved) |
| Apply it | `tg apply advice.json --namespace lab --prom $P --journal journal.jsonl --approve` |
| Give the agent a goal | `tg --curves curves --forecast-mins 30 operate "<goal>" --namespace lab --prom $P --approve` |
| Keep it operating | add `--every 600` |
| Run the loop without an agent | `tg --curves curves --forecast-mins 30 run --namespace lab --prom $P --approve` |
| Hand freed GPUs to batch | add `--batch-quota batch/a100=NVIDIA-A100-SXM4-40GB` |
| Set or tune a router weight | `tg tune epp/hot-epp/prefix-cache-scorer --values 2,6 --namespace lab --prom $P --approve` |
| Scale a Dynamo service | `tg set dgd/<graph>/<service>=2 --namespace lab --prom $P --approve` |
| Split traffic across providers | `tg route lab/routes.json --demand-tpm 2400 --gateway gateway --namespace lab --prom $P --approve` |
| Place models across clusters | `tg --curves curves place --url east=$P1 --url west=$P2 --prices prices.json --out plans/` |
| Decide what to reserve | `tg --buy lab/prices.example.json --curves curves prom --url $P --hours 24` |
| Verify the record | `tg journal journal.jsonl` |
| Use it from another agent | `tg mcp --url $P` (MCP server on stdio) |
| Trace it | set `OTEL_EXPORTER_OTLP_ENDPOINT`; agent turns are `gen_ai` spans |

Nothing changes a cluster without `--approve`. Without it, every command prints its plan.

| Lab script | Proves |
|---|---|
| `lab/e2e.sh` | Every stage against the lab's known layout. Runs in CI. |
| `lab/replay.sh` | The public Azure LLM trace through the llm-d router. |
| `lab/xc.sh` | A second cluster with a different GPU type and the real Dynamo operator: measure, place, and move a model across the two. |
| `lab/soak.sh` | A model used one minute in forty is slept, is awake for its next burst, and loses no request. |
| `lab/measure.sh` | The program the agent runs to measure a model it cannot size (`operate --measure-cmd lab/measure.sh`). |
| `lab/aws/` | The real-GPU run on AWS: an A10G and a T4, real vLLM and DCGM exporter, the measured curves. About $1.80 an hour; not part of CI. |
| `lab/fleet-halt.sh` | The fleet halt: a first change that cannot succeed is rolled back and nothing else changes in either cluster. Calls the Claude API. |
| `lab/hub.sh` | The fleet agent installed from the chart as an in-cluster hub, one least-privilege kubeconfig per cluster. Calls the Claude API. |
| `lab/measure-job.sh` | The agent's load test as a Job in the cluster: it measures a model it cannot size and saves the curve to a ConfigMap. Calls the Claude API. |
| `lab/react.sh` | The fast path: a sleeping provider is woken when requests reach the gateway, and a flooded model gets a second replica without waiting for the cycle. |
| `lab/rollback.sh` | The agent, told to shrink an overloaded model, is rolled back, gets no further change, and the next cycle is a dry run. |

## Against your cluster

```sh
cargo install --git https://github.com/dshakes/tokengrid tokengrid
tokengrid start --url http://prometheus:9090 --namespace <your models>
```

To run it in the cluster, with only the access it uses (it cannot delete, create pods or read secrets):

```sh
docker build -t <your registry>/tokengrid:0.0.1 . && docker push <your registry>/tokengrid:0.0.1
helm -n <your models> install tokengrid deploy/chart \
  --set image.repository=<your registry>/tokengrid --set image.tag=0.0.1 --set prometheus=http://prometheus:9090
```

Give it your capacity curves as a ConfigMap (`--set curves.configMap=<name>`); without them it has nothing to size on. As installed it only proposes. `--set approve=true` lets it act; `--set goal="..."` runs the operator agent on a loop. Without Helm, `deploy/tokengrid.yaml` is the same chart rendered with its defaults. There is no published image yet: tagging a release builds the image and the chart. [Every value and what the service account may do](https://dshakes.github.io/tokengrid/docs.html#deploy).

It expects the NVIDIA DCGM exporter and vLLM metrics in Prometheus. Label names vary between installs; the joins are in [crates/tokengrid/src/prom.rs](crates/tokengrid/src/prom.rs). The agent calls `claude-opus-5-6` with a hard token cap per run (`--agent-max-tokens`).

## What is real today

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/stages-dark.svg">
  <img src="docs/assets/stages-light.svg" alt="Stages: observe, measure, advise, act on GPUs, providers, global" width="100%">
</picture>

"Lab" means it ran end to end on local clusters with **simulated GPUs**. One run has been made on real GPUs: an A10G and a T4 on AWS with real vLLM and the real DCGM exporter, about 75 minutes, one small model. The lab checks the method and the plumbing; that run checks they hold on real hardware once. It is not a performance study.

<!-- status:start (generated from docs/data/status.json by docs/data/bundle.py) -->
| Piece | Today | Checked in | Not yet |
|---|---|---|---|
| Observe | Where reserved GPU-hours go, one or several clusters | lab, CI; real A10G and T4 on AWS through the real DCGM exporter | GPUs other than NVIDIA |
| Measure | Capacity curve per model and GPU type | lab; real vLLM on an A10G and a T4 on AWS | Larger models and multi-GPU replicas |
| Advise | Replicas from forecast demand; replay; backtest | lab, CI | A learned forecast; llm-d's simulator as the twin |
| Act on GPUs | Replicas, sleep and wake, Kueue quota, llm-d scorer weights, Dynamo service replicas, HPA and KEDA bounds; a fast path between cycles for queues and wake-on-request; verify and roll back | lab, CI; Dynamo against the real 1.4.2 operator with its mocker engine; the fast path, an HPA floor and a KEDA 2.21.2 floor live in the lab; sleep, wake and a rollback on real GPUs on AWS | Dynamo serving on GPUs |
| Providers | Cheapest-first split, applied to a LiteLLM gateway; requests, failures and tokens per provider read from the gateway's metrics | lab, CI | Provider billing APIs; gateways other than LiteLLM |
| Global | Placement across clusters and GPU types, with optional cover for losing a cluster; what to reserve | lab with two clusters: measured, placed, applied, traffic moved; the fleet agent run from the chart as an in-cluster hub | A solver in place of the greedy placement |
| Agent | Operates toward a goal in one cluster or across several, one gated and verified change at a time; investigates a rollback without being able to change anything; reads its earlier runs; can run your load test; answers questions | lab, live runs: a rollback, a two-cycle continuous run, its own load test, a run from inside the cluster, one run that moved a model across two clusters, and an investigation of a real rollback; the gate in unit tests; one run on real GPUs on AWS; a forced fleet halt across two clusters; its load test run as a Job in the cluster | Continuous mode run for days; measurement from inside the cluster |
| Deploy | Non-root image pinned by digest, Helm chart, least-privilege RBAC, runs as a controller in the cluster | lab: controller and the agent both ran from the chart with approval; image build and chart checks in CI | A published image and chart (built when a release is tagged) |
| Records | Hash-chained journal, OpenTelemetry traces, MCP server | lab | A replicated event log |
<!-- status:end -->

Known limits, plainly: the forecast is seasonal-naive, so a first-ever burst is a surprise, and a period shorter than about half an hour never sleeps; placement is greedy, not a solver; lowering a Kueue quota does not evict jobs already admitted; the fast path only adds capacity and requests that arrive while a model wakes still fail or wait at your gateway; provider usage is read from a LiteLLM gateway's metrics, not from provider billing; the cross-cluster agent is a command-line run, there is no in-cluster hub.

## Repository

| Path | Holds |
|---|---|
| [crates/tokengrid](crates/tokengrid) | The `tokengrid` command and library (Rust) |
| [deploy/](deploy/) | Helm chart and the plain manifest rendered from it, least-privilege RBAC; `Dockerfile` at the root |
| [lab/](lab/) | Local clusters, gateway and providers, trace replay, load sweep, end-to-end check, two-cluster, soak and rollback drills |
| [docs/DESIGN.md](docs/DESIGN.md) | Rules, adapters, stack, stages and gates |
| [docs/](docs/) | The site and docs page, their recorded data (`data/`), and the artwork generators (`assets/art.py`, `assets/demo.py`) |
| [research/killtests/](research/killtests/) | Earlier Python prototypes |

## Development

```sh
cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked
cargo deny check
```

Rust 2024, `unsafe` forbidden, no `unwrap` outside tests.

## Built on

llm-d (router, inference simulator), Kueue, LiteLLM, NVIDIA Dynamo (operator and mocker engine), inference-perf, Gateway API Inference Extension, the Run:ai fake GPU operator, and the Azure public LLM inference trace.

## Licence

Apache-2.0
