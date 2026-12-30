<a href="https://dshakes.github.io/tokengrid/">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-dark.svg">
    <img src="docs/assets/hero-light.svg" alt="Tokengrid: the decision plane for LLM inference" width="100%">
  </picture>
</a>

<p align="center">
  <a href="https://dshakes.github.io/tokengrid/"><b>Interactive site</b></a> ·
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

Grey dots are requests: they never touch Tokengrid. Green dots are decisions. [Click through the same diagram on the site](https://dshakes.github.io/tokengrid/#how) to see the command behind each box and what it printed.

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
| Scale a Dynamo service | `tg set dgd/vllm/decode=2 --namespace lab --prom $P --approve` |
| Split traffic across providers | `tg route lab/routes.json --demand-tpm 2400 --gateway gateway --namespace lab --prom $P --approve` |
| Place models across clusters | `tg --curves curves place --url east=$P1 --url west=$P2 --prices prices.json --out plans/` |
| Decide what to reserve | `tg --buy lab/prices.example.json --curves curves prom --url $P --hours 24` |
| Verify the record | `tg journal journal.jsonl` |
| Use it from another agent | `tg mcp --url $P` (MCP server on stdio) |
| Trace it | set `OTEL_EXPORTER_OTLP_ENDPOINT`; agent turns are `gen_ai` spans |

Nothing changes a cluster without `--approve`. Without it, every command prints its plan.

`lab/e2e.sh` asserts every stage against the lab's known layout. `lab/replay.sh` sends the public Azure LLM trace through the llm-d router.

## Against your cluster

```sh
cargo install --git https://github.com/dshakes/tokengrid tokengrid
tokengrid start --url http://prometheus:9090 --namespace <your models>
```

To run it in the cluster, with only the access it uses (it cannot delete, create pods or read secrets):

```sh
docker build -t <your registry>/tokengrid:0.0.1 . && docker push <your registry>/tokengrid:0.0.1
kubectl -n <your models> apply -f deploy/tokengrid.yaml     # set the image and Prometheus URL first
```

As shipped it only proposes. There is no published image yet: tagging a release builds one.

It expects the NVIDIA DCGM exporter and vLLM metrics in Prometheus. Label names vary between installs; the joins are in [crates/tokengrid/src/prom.rs](crates/tokengrid/src/prom.rs). The agent calls `claude-opus-5-6` with a hard token cap per run (`--agent-max-tokens`).

## What is real today

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/stages-dark.svg">
  <img src="docs/assets/stages-light.svg" alt="Stages: observe, measure, advise, act on GPUs, providers, global" width="100%">
</picture>

"Lab" means it ran end to end on a local cluster with **simulated GPUs**. Nothing has run on real GPUs yet, so the lab checks the method and the plumbing, not GPU performance.

| Piece | Today | Checked in | Not yet |
|---|---|---|---|
| Observe | Where reserved GPU-hours go, one or several clusters | lab, CI | Per-cluster breakdown |
| Measure | Capacity curve per model and GPU type | lab, CI | Real GPUs |
| Advise | Replicas from forecast demand; replay; backtest | lab, CI | A learned forecast; llm-d's simulator as the twin |
| Act on GPUs | Replicas, sleep and wake, Kueue quota, llm-d scorer weights, Dynamo replicas; verify and roll back | lab (Dynamo: a stand-in type, no operator) | Sleeping a bursty model and waking it in time, shown end to end; waking on a request nobody forecast |
| Providers | Cheapest-first split, applied to a LiteLLM gateway | lab, CI | Reading provider usage and errors |
| Global | Placement across clusters and GPU types; what to reserve | unit tests; lab with one cluster under two names | Two real clusters; cover for losing one |
| Agent | Operates toward a goal, one gated and verified change at a time; reads its earlier runs; answers questions | lab, live runs; the gate in unit tests | Continuous mode run for days; a rollback seen in a live agent run; agents that run the measurements |
| Deploy | Non-root image, least-privilege RBAC, runs as a controller in the cluster | lab (proposing only); image build in CI | A published image; a Helm chart |
| Records | Hash-chained journal, OpenTelemetry traces, MCP server | lab | A replicated event log |

Known limits, plainly: the forecast is seasonal-naive, so a first-ever burst is a surprise; placement is greedy, not a solver; lowering a Kueue quota does not evict jobs already admitted; the hub hands sites plan files, there is no hub server.

## Repository

| Path | Holds |
|---|---|
| [crates/tokengrid](crates/tokengrid) | The `tokengrid` command and library (Rust) |
| [deploy/](deploy/) | In-cluster controller with least-privilege RBAC; `Dockerfile` at the root |
| [lab/](lab/) | Local cluster, gateway and providers, trace replay, load sweep, end-to-end check |
| [docs/DESIGN.md](docs/DESIGN.md) | Rules, adapters, stack, stages and gates |
| [docs/](docs/) | The site, its recorded data (`data/`), and the artwork generators (`assets/art.py`, `assets/demo.py`) |
| [research/killtests/](research/killtests/) | Earlier Python prototypes |

## Development

```sh
cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked
cargo deny check
```

Rust 2024, `unsafe` forbidden, no `unwrap` outside tests.

## Built on

llm-d (router, inference simulator), Kueue, LiteLLM, NVIDIA Dynamo's API types, inference-perf, Gateway API Inference Extension, the Run:ai fake GPU operator, and the Azure public LLM inference trace.

## Licence

Apache-2.0
