use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use tokengrid::apply::Adapter as _;
use tokengrid::apply::{Step, Verifier};
use tokengrid::forecast::Forecast;
use tokengrid::{
    Bucket, Report, Sample, advise, agent, analyse, apply, billing, buy, curve, demo, drop_windows,
    gateway, journal, k8s, mcp, place, prom, replay, trace,
};

/// Read-only audit of where reserved GPU-hours go and what they produce.
#[derive(Parser)]
#[command(version, about)]
#[allow(clippy::struct_excessive_bools)] // command-line switches
struct Cli {
    #[command(subcommand)]
    source: Source,
    /// A replica below this share of its own busy level counts as lightly loaded.
    #[arg(long, global = true, default_value_t = 0.3)]
    light: f64,
    /// Print the report as JSON.
    #[arg(long, global = true)]
    json: bool,
    /// Stage 2: instead of the report, propose replica counts using the capacity
    /// curves (JSON files written by `curve`) in this directory.
    #[arg(long, global = true)]
    advise: Option<PathBuf>,
    /// Spare capacity to keep above observed peak, as a fraction.
    #[arg(long, global = true, default_value_t = 0.2)]
    headroom: f64,
    /// With `--advise` or `run`: let the capacity agent read the evidence, replay its
    /// choice, pick the headroom and say what to measure next. Calls the Claude API. The
    /// agent only proposes; with `run --approve` its checked proposal is then applied.
    #[arg(long, global = true)]
    agent: bool,
    /// For `place` and `operate-fleet`: keep enough capacity outside any one cluster
    /// to carry each model's demand if that cluster is lost. Costs GPUs; what cannot
    /// be covered is listed as `uncovered`.
    #[arg(long, global = true)]
    survive_loss: bool,
    /// Hard ceiling on input plus output tokens for one agent run.
    #[arg(long, global = true, default_value_t = 150_000)]
    agent_max_tokens: i64,
    /// Hard ceiling on model turns for one agent run.
    #[arg(long, global = true, default_value_t = 8)]
    agent_max_turns: u32,
    /// Ignore samples inside `START:END` (Unix seconds), for example a load test
    /// that `lab/sweep.sh` recorded. Repeatable.
    #[arg(long, global = true, value_parser = window)]
    exclude_window: Vec<(i64, i64)>,
    /// Replay the samples against this advice file and report where the proposal
    /// would have run over capacity. Exits 4 when the proposal makes any group worse.
    #[arg(long, global = true)]
    replay: Option<PathBuf>,
    /// Stage 5: reservation advice from a prices file,
    /// `{"<gpu type>": {"reserved_hourly": 1.0, "on_demand_hourly": 2.5}}`.
    #[arg(long, global = true)]
    buy: Option<PathBuf>,
    /// Capacity curves for `--buy`. Without them a GPU counts as needed whenever it did work.
    #[arg(long, global = true)]
    curves: Option<PathBuf>,
    /// Append what was proposed and done to this hash-chained file, or to
    /// `nats://host:4222/<stream>` (auth: `NATS_CREDS` or `NATS_TOKEN`; `NATS_CA` for a private certificate authority).
    #[arg(long, global = true)]
    journal: Option<PathBuf>,
    /// Copies of a `nats://` journal stream created by this run; 3 in production.
    #[arg(long, global = true, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=5))]
    journal_replicas: u8,
    /// Size on the demand expected over the next this many minutes instead of the
    /// window's peak. A model with nothing expected sleeps; one asleep with demand
    /// due is woken. Set it longer than a model takes to start.
    #[arg(long, global = true)]
    forecast_mins: Option<i64>,
    /// With `--advise` and `--forecast-mins`: instead of advice, backtest the forecast
    /// over the window, step by step as the controller would have run it. Exits 4 when
    /// demand would have arrived that it did not size for.
    #[arg(long, global = true, requires = "forecast_mins", requires = "advise")]
    backtest: bool,
    /// The period demand repeats on, in minutes: 1440 for a day, 10080 for a week.
    /// Learned from each model's history when not given.
    #[arg(long, global = true)]
    season_mins: Option<i64>,
    /// With `--forecast-mins`: the share of past under-forecasts the learned margin
    /// covers. `--headroom` stays as the floor under it; 0 turns the margin off.
    #[arg(long, global = true, default_value_t = 0.95, value_parser = quantile)]
    forecast_quantile: f64,
    /// Read GPUs with this `PromQL` instead of the NVIDIA DCGM query. One series per
    /// GPU, value 0-100, with labels `gpu` (index on the node), `Hostname` or
    /// `hostname`, `modelName` (GPU type, as in prices files), and `exported_pod` or
    /// `pod` naming the model server's pod that holds it (no such pod: unallocated).
    /// The report is built from which series exist and their labels, not the value.
    #[arg(long, global = true, value_name = "PROMQL")]
    gpu_query: Option<String>,
    /// A built-in GPU query: `nvidia` (DCGM exporter, the default) or `amd`
    /// (AMD's device-metrics-exporter).
    #[arg(long, global = true, value_name = "VENDOR")]
    gpu_vendor: Option<prom::GpuVendor>,
    /// Whose metric names to read on the model servers: `vllm` (the default) or
    /// `sglang`.
    #[arg(long, global = true, value_name = "SERVER", default_value = "vllm")]
    model_server: prom::ModelServer,
}

fn quantile(s: &str) -> Result<f64, String> {
    s.parse()
        .ok()
        .filter(|q| (0.0..1.0).contains(q))
        .ok_or_else(|| "must be at least 0 and below 1".to_owned())
}

/// What every command that changes the cluster needs.
#[derive(clap::Args)]
struct Act {
    /// The only namespace this run may touch.
    #[arg(long)]
    namespace: String,
    /// Prometheus used to verify the fleet after each change.
    #[arg(long)]
    prom: String,
    /// First-token target in seconds; must be a vLLM histogram bucket bound.
    #[arg(long, default_value = "1.0", value_parser = seconds)]
    ttft: String,
    /// Share of requests that must meet the target after each change.
    #[arg(long, default_value_t = 0.95)]
    min_share: f64,
    /// Seconds to wait after each change before verifying.
    #[arg(long, default_value_t = 120)]
    settle: u64,
    /// Make the changes. Without this the run only prints its plan.
    #[arg(long)]
    approve: bool,
}

impl Act {
    fn health(&self) -> PromHealth<'_> {
        PromHealth {
            url: &self.prom,
            le: &self.ttft,
            window: self.settle.max(60),
            min_share: self.min_share,
        }
    }
}

fn window(s: &str) -> Result<(i64, i64), String> {
    let (a, b) = s.split_once(':').ok_or("expected START:END")?;
    Ok((
        a.parse().map_err(|_| "START is not a number")?,
        b.parse().map_err(|_| "END is not a number")?,
    ))
}

#[derive(Subcommand)]
enum Source {
    /// Query a Prometheus that scrapes a GPU exporter (see `--gpu-vendor`) and vLLM. Set `PROM_TOKEN` for bearer auth.
    Prom {
        /// Repeat for several clusters. `name=URL` labels a cluster; GPUs and pods
        /// are then reported as `name/...`.
        #[arg(long, required = true)]
        url: Vec<String>,
        #[arg(long, default_value_t = 24.0)]
        hours: f64,
        /// First-token target in seconds; must be a vLLM histogram bucket bound.
        #[arg(long, default_value = "1.0", value_parser = seconds)]
        ttft: String,
    },
    /// Read samples from CSV: `ts,gpu,gpu_type,pod,model,tokens,ttft_ok`
    Csv { path: PathBuf },
    /// One synthetic day on a ten-GPU fleet.
    Demo,
    /// Stage 1: fit a capacity curve from an inference-perf stepped-rate report directory.
    Curve {
        dir: PathBuf,
        #[arg(long)]
        model: String,
        #[arg(long)]
        gpu_type: String,
        /// p95 first-token target in seconds.
        #[arg(long, default_value_t = 1.0)]
        ttft: f64,
    },
    /// Stage 3: apply advice (JSON from `--advise`) to Deployments in one namespace.
    /// Prints the plan and changes nothing unless `--approve` is given.
    Apply {
        advice: PathBuf,
        #[command(flatten)]
        act: Act,
        /// Give GPUs the plan leaves free to batch work: `<clusterqueue>/<flavor>=<gpu type>`
        /// sets that Kueue quota to the GPUs of that type not held by model servers. Repeatable.
        #[arg(long)]
        batch_quota: Vec<String>,
        /// Name the workload for a model yourself: `<model>=<target>`, for anything that is
        /// not a Deployment, such as `lab/hot=dgd/vllm/decode` for Dynamo. Repeatable.
        #[arg(long)]
        target: Vec<String>,
    },
    /// Set any target to a value with the same verify and rollback as `apply`:
    /// `set epp/hot-epp/prefix-cache-scorer=4 dgd/vllm/decode=2`.
    Set {
        /// `<target>=<value>`. Targets are listed in `k8s.rs`.
        #[arg(required = true)]
        changes: Vec<String>,
        #[command(flatten)]
        act: Act,
    },
    /// Try values on one target under live traffic and keep the one with the lowest p95
    /// time to first token. A value must beat the current one by 5% to replace it.
    Tune {
        target: String,
        #[arg(long, value_delimiter = ',', required = true)]
        values: Vec<i32>,
        /// `PromQL` label matcher for the pods the target serves, such as `pod=~"hot-.*"`.
        #[arg(long = "match", default_value = "")]
        matcher: String,
        #[command(flatten)]
        act: Act,
    },
    /// The site controller: observe, advise and, with `--approve`, apply, on a loop.
    /// Uses `--curves`, `--headroom`, `--forecast-mins` and `--journal`.
    Run {
        /// History to size on, in hours.
        #[arg(long, default_value_t = 24.0)]
        hours: f64,
        /// Seconds between cycles.
        #[arg(long, default_value_t = 300)]
        interval: u64,
        /// One cycle, then exit.
        #[arg(long)]
        once: bool,
        /// Between cycles, check this often (seconds) and act at once: add a replica to
        /// a model whose requests are queueing, and wake what `--wake-on` asks for.
        /// One such change per target per cycle. 0 turns it off.
        #[arg(long, default_value_t = 0)]
        react: u64,
        /// The most replicas `--react` may add to one target above the count it first
        /// found there. Scaling back down is the regular cycle's job.
        #[arg(long, default_value_t = 2)]
        react_max: i32,
        /// `TARGET=PROMQL`: wake TARGET from zero when the query returns a value above
        /// zero, such as a gateway's count of requests for that model in the last minute.
        #[arg(long, value_name = "TARGET=PROMQL")]
        wake_on: Vec<String>,
        /// A cycle that wants more changes than this only proposes them.
        #[arg(long, default_value_t = 3)]
        max_changes: usize,
        /// As for `apply`.
        #[arg(long)]
        batch_quota: Vec<String>,
        /// As for `apply`.
        #[arg(long)]
        target: Vec<String>,
        #[command(flatten)]
        act: Act,
    },
    /// Stage 5: place every measured model across clusters and GPU types, cheapest
    /// per token first. Prints one advice file per cluster and the gateway weights.
    Place {
        /// As for `prom`: repeat with `name=URL` for several clusters.
        #[arg(long, required = true)]
        url: Vec<String>,
        #[arg(long, default_value_t = 24.0)]
        hours: f64,
        #[arg(long, default_value = "1.0", value_parser = seconds)]
        ttft: String,
        /// Prices file as for `--buy`; the reserved price is the cost of a GPU.
        #[arg(long)]
        prices: Option<PathBuf>,
        /// Also write `<cluster>.json` advice files here, one for each cluster's `apply`.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Give the operator agent a goal in plain words. It reads the fleet, plans, makes one
    /// change at a time through the gate, sees each result and decides the next. Every
    /// change is a dry run unless `--approve` is given. Calls the Claude API.
    Operate {
        /// For example: "free as many GPUs for batch as is safe".
        goal: String,
        #[arg(long, default_value_t = 1.0)]
        hours: f64,
        /// Changes the agent may make in one run.
        #[arg(long, default_value_t = 4)]
        max_changes: usize,
        /// Model turns the agent may take in one run.
        #[arg(long, default_value_t = 24)]
        turns: u32,
        /// Keep operating: observe again and pursue the goal every this many seconds.
        /// After a rollback it keeps reporting but stops changing things.
        #[arg(long, value_name = "SECONDS")]
        every: Option<u64>,
        /// Let the agent set this target anywhere in a range, beyond the planner's own
        /// changes: `epp/hot-epp/prefix-cache-scorer=1..6`. Repeatable.
        #[arg(long, value_name = "TARGET=MIN..MAX")]
        allow: Vec<String>,
        /// As for `apply`.
        #[arg(long, value_name = "QUEUE/FLAVOR=GPU_TYPE")]
        batch_quota: Vec<String>,
        /// As for `apply`.
        #[arg(long, value_name = "MODEL=TARGET")]
        target: Vec<String>,
        /// Let the agent measure a model it cannot size: a program run as
        /// `PROGRAM <model> <gpu_type>` that load-tests it and prints the capacity curve
        /// (as `tokengrid curve` does). Once per run, only with `--approve`, and the
        /// curve is saved to `--curves`. See `lab/measure.sh`.
        #[arg(long, value_name = "PROGRAM")]
        measure_cmd: Option<PathBuf>,
        /// As `--measure-cmd`, run in the cluster: a `batch/v1` Job (a JSON file) whose
        /// pod's log is the capacity curve. Every container gets `TOKENGRID_MODEL` and
        /// `TOKENGRID_GPU_TYPE`. Up to 30 minutes. See `lab/measure-job.json`.
        #[arg(long, value_name = "FILE", conflicts_with = "measure_cmd")]
        measure_job: Option<PathBuf>,
        /// Save a measured curve in this `ConfigMap` instead of `--curves`, for a pod
        /// that mounts its curves read-only.
        #[arg(long, value_name = "NAME")]
        curves_configmap: Option<String>,
        #[command(flatten)]
        act: Act,
    },
    /// The investigator agent: explains, from the journal, the metrics and the pods,
    /// why a change was rolled back or a model is not ready, and proposes one next
    /// step. It cannot change anything. Calls the Claude API.
    Investigate {
        /// What to look into. Without it: the most recent rollback or failure.
        question: Option<String>,
        #[arg(long, default_value_t = 1.0)]
        hours: f64,
        #[arg(long, default_value_t = 16)]
        turns: u32,
        #[command(flatten)]
        act: Act,
    },
    /// As `operate`, across clusters in one run: the plan comes from `place` (each
    /// model where a token is cheapest), and every change is applied in its own
    /// cluster and verified against that cluster's latency. Calls the Claude API.
    OperateFleet {
        goal: String,
        /// One per cluster: `NAME=KUBECONFIG,PROMETHEUS_URL`.
        #[arg(long, required = true, value_name = "NAME=KUBECONFIG,URL")]
        cluster: Vec<String>,
        /// The namespace the models run in, in every cluster.
        #[arg(long)]
        namespace: String,
        #[arg(long, default_value_t = 1.0)]
        hours: f64,
        /// Prices file as for `place`.
        #[arg(long)]
        prices: Option<PathBuf>,
        /// The gateway that splits one model across the clusters, with a route named
        /// after each: `CLUSTER:GATEWAY=MODEL`. GATEWAY is as for `route --gateway`.
        #[arg(long, value_name = "CLUSTER:GATEWAY=MODEL")]
        gateway: Option<String>,
        /// Keep operating: run again every this many seconds. After a rollback in any
        /// cluster, later runs are dry runs.
        #[arg(long)]
        every: Option<u64>,
        #[arg(long, default_value_t = 6)]
        max_changes: usize,
        #[arg(long, default_value_t = 24)]
        turns: u32,
        #[arg(long, default_value = "1.0", value_parser = seconds)]
        ttft: String,
        #[arg(long, default_value_t = 0.95)]
        min_share: f64,
        #[arg(long, default_value_t = 120)]
        settle: u64,
        #[arg(long)]
        approve: bool,
    },
    /// Ask a question about the fleet in plain words. The agent answers from the same
    /// read-only evidence, within the `--agent-max-*` limits. Calls the Claude API.
    Ask {
        question: String,
        /// As for `prom`.
        #[arg(long, required = true)]
        url: Vec<String>,
        #[arg(long, default_value_t = 24.0)]
        hours: f64,
        #[arg(long, default_value = "1.0", value_parser = seconds)]
        ttft: String,
    },
    /// Guided first run, no flags needed: finds your Prometheus and model servers, connects,
    /// checks what it needs, shows how much of the fleet is idle and prints the commands for
    /// your cluster. In a terminal it then answers questions in plain words. Changes nothing.
    Start {
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        namespace: Option<String>,
        #[arg(long, value_parser = seconds)]
        ttft: Option<String>,
    },
    /// Stage 4: split one model's traffic across routes (own GPUs, providers) from a
    /// routes file, cheapest first within limits. With `--gateway`, apply the weights
    /// to a `LiteLLM` gateway or a Gateway API `HTTPRoute`; a dry run unless `--approve`
    /// is given.
    Route {
        /// JSON array of `{name, price_per_mtok, tokens_per_min_limit, error_rate}`.
        routes: PathBuf,
        /// Tokens per minute to place.
        #[arg(long)]
        demand_tpm: f64,
        /// A route failing more often than this gets no traffic.
        #[arg(long, default_value_t = 0.05)]
        max_error_rate: f64,
        /// The `ConfigMap` and Deployment name of a `LiteLLM` gateway, or
        /// `httproute/<name>/<rule>` (in `--namespace`; routes are its backendRef names).
        #[arg(long, requires = "namespace", requires = "prom")]
        gateway: Option<String>,
        #[arg(long)]
        namespace: Option<String>,
        #[arg(long)]
        prom: Option<String>,
        #[arg(long, default_value = "1.0", value_parser = seconds)]
        ttft: String,
        #[arg(long, default_value_t = 0.95)]
        min_share: f64,
        #[arg(long, default_value_t = 120)]
        settle: u64,
        #[arg(long)]
        approve: bool,
    },
    /// Check the audit journal's hash chain.
    Journal { path: PathBuf },
    /// Serve the fleet to a coding agent (Claude Code, Cursor, Codex) or any other client
    /// over the Model Context Protocol, on standard input and output: the fleet report,
    /// replica advice, live latency and, with `--journal`, what was changed lately.
    /// Read-only. With no `--url` it finds the Prometheus in the cluster itself.
    Mcp {
        /// As for `prom`: repeatable, `name=URL` for several clusters.
        #[arg(long)]
        url: Vec<String>,
        #[arg(long, default_value = "1.0", value_parser = seconds)]
        ttft: String,
        /// Capacity curves for replica advice.
        #[arg(long)]
        curves: Option<PathBuf>,
    },
    /// What a scraped `LiteLLM` gateway sent to each provider, hosted APIs included:
    /// requests, failures and output tokens per provider and route.
    Providers {
        #[arg(long)]
        url: String,
        #[arg(long, default_value_t = 60, conflicts_with = "billed")]
        minutes: u64,
        /// Add what each provider billed. Reads `ANTHROPIC_ADMIN_KEY` and
        /// `OPENAI_ADMIN_KEY` from the environment; calls those providers' cost APIs.
        #[arg(long)]
        billed: bool,
        /// With `--billed`: the window, rounded up to whole UTC days that have ended
        /// (default 24).
        #[arg(long, requires = "billed", value_parser = clap::value_parser!(u32).range(1..=8760))]
        hours: Option<u32>,
        /// With `--billed`: a routes file as for `route`, to estimate spend from its
        /// prices and show the difference.
        #[arg(long, requires = "billed")]
        routes: Option<PathBuf>,
    },
    /// Write the scrape configuration a new install is missing, for you to review and
    /// apply: one `PodMonitor` per model server found in the namespace. Applies nothing.
    Onboard {
        #[arg(long)]
        namespace: String,
        /// Where to write the files.
        #[arg(long, default_value = "tokengrid-onboarding")]
        out: PathBuf,
    },
    /// First run: check that everything Tokengrid needs is reachable and say what to do next.
    Doctor {
        #[arg(long)]
        url: String,
        #[arg(long, default_value = "1.0", value_parser = seconds)]
        ttft: String,
        /// Also check access to Deployments in this namespace.
        #[arg(long)]
        namespace: Option<String>,
    },
}

/// A latency bound for the command line. It is written into `PromQL` as a bucket bound,
/// so only a plain positive number is let through.
fn seconds(s: &str) -> Result<String, String> {
    let plain = s.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    match s.parse::<f64>() {
        Ok(v) if plain && v.is_finite() && v > 0.0 => Ok(s.to_owned()),
        _ => Err("must be a number of seconds, such as 1.0 or 0.5".into()),
    }
}

struct PromHealth<'a> {
    url: &'a str,
    le: &'a str,
    window: u64,
    min_share: f64,
}
impl Verifier for PromHealth<'_> {
    async fn healthy(&self) -> Result<apply::Health> {
        Ok(
            match prom::slo_share(self.url, self.le, self.window).await? {
                None => apply::Health::NoTraffic,
                Some(share) if share >= self.min_share => apply::Health::Met,
                Some(_) => apply::Health::Missed,
            },
        )
    }
}

async fn execute(
    steps: Vec<Step>,
    stale: &[String],
    cluster: &k8s::Deployments,
    act: &Act,
    journal: Option<&std::path::Path>,
) -> Result<bool> {
    execute_as(steps, stale, cluster, act, act.approve, journal).await
}

/// Print the plan, or apply it when approved. Records both in the journal.
async fn execute_as(
    steps: Vec<Step>,
    stale: &[String],
    cluster: &k8s::Deployments,
    act: &Act,
    approve: bool,
    journal: Option<&std::path::Path>,
) -> Result<bool> {
    let (namespace, health) = (act.namespace.as_str(), act.health());
    let steps = apply::ordered(steps);
    let (out, ok) = if approve {
        let (log, ok) = apply::run(
            &steps,
            cluster,
            &health,
            std::time::Duration::from_secs(act.settle),
        )
        .await?;
        (
            serde_json::json!({ "ok": ok, "namespace": namespace, "events": log, "stale": stale }),
            ok,
        )
    } else {
        (
            serde_json::json!({ "dry_run": true, "namespace": namespace, "steps": steps, "stale": stale }),
            true,
        )
    };
    // Printed first, so the record exists somewhere if the journal is away.
    println!("{}", serde_json::to_string_pretty(&out)?);
    if let Some(path) = journal {
        journal::append(path, &out)
            .await
            .context(journal::Unrecorded)?;
    }
    Ok(ok)
}

/// Turn advice into steps against the cluster. Also returns the models whose
/// workload could not be found: the advice is stale for them.
#[allow(clippy::too_many_lines)]
async fn plan(
    advice: &advise::Advice,
    cluster: &k8s::Deployments,
    batch_quota: &[String],
    targets: &[String],
) -> Result<(Vec<Step>, Vec<String>)> {
    let mut steps = Vec::new();
    let mut stale = Vec::new();
    let mut asleep = std::collections::BTreeSet::new();
    for c in &advice.changes {
        let mut target = targets
            .iter()
            .filter_map(|t| t.split_once('='))
            .find(|(model, _)| *model == c.model)
            .map(|(_, target)| target.to_owned());
        // An autoscaler owns this model's replicas: the plan moves its bound, not the
        // replicas, and the autoscaler keeps reacting above it.
        if let Some(bound) = target
            .as_deref()
            .filter(|t| t.starts_with("hpa/") || t.starts_with("keda/"))
        {
            if let Some(to) = c.proposed {
                // An HPA cannot go below one without a feature gate.
                let to = i32::try_from(to)?.max(i32::from(bound.starts_with("hpa/")));
                let from = cluster.get(bound).await?;
                if from != to {
                    steps.push(Step {
                        target: bound.to_owned(),
                        model: c.model.clone(),
                        from,
                        to,
                    });
                }
            }
            continue;
        }
        let mut running = false;
        for pod in &c.pods {
            if let Some(owner) = cluster.owner_of(pod).await? {
                running = true;
                target.get_or_insert(owner);
            }
        }
        // Its pods are gone, but the Deployment they belonged to may not be.
        let mut current = c.current;
        if !running {
            let mut owner = target.clone();
            for pod in &c.pods {
                if owner.is_none() {
                    owner = cluster.slept_owner(pod).await?;
                }
            }
            // At zero replicas it is asleep, whatever the metrics say: they lag
            // the cluster by a step or two after a change.
            if let Some(owner) = owner
                && (c.current == 0 || cluster.get(&owner).await? == 0)
            {
                target = Some(owner);
                current = 0;
                asleep.insert(c.model.as_str());
            }
        }
        // For a model that is asleep, the latest step is demand from before it slept.
        let due = c
            .ahead_tokens_per_sec
            .or(c.forecast_tokens_per_sec)
            .unwrap_or(c.peak_tokens_per_sec)
            > 0.0;
        let to = match c.proposed {
            // Asleep with demand due: wake it, measured or not.
            _ if current == 0 && due => c.proposed.unwrap_or(1).max(1),
            // Asleep with nothing due: leave it asleep. The advice may still size it from
            // metrics recorded before it slept.
            _ if current == 0 => continue,
            Some(to) => to,
            None => continue,
        };
        if current == 0 && to == 0 {
            continue;
        }
        // Every pod the plan named is gone: the plan is stale for this model.
        let Some(target) = target else {
            stale.push(c.model.clone());
            continue;
        };
        steps.push(Step {
            target,
            model: c.model.clone(),
            from: i32::try_from(current)?,
            to: i32::try_from(to)?,
        });
    }
    // GPUs of each type the plan leaves to model servers: the planned count where
    // a step exists, otherwise what is held now.
    for spec in batch_quota {
        let (target, gpu_type) = spec
            .split_once('=')
            .context("--batch-quota expects <clusterqueue>/<flavor>=<gpu type>")?;
        let total = *advice
            .gpus
            .get(gpu_type)
            .with_context(|| format!("the advice file saw no {gpu_type} GPUs"))?;
        let serving: usize = advice
            .changes
            .iter()
            .filter(|c| c.gpu_type == gpu_type)
            .map(|c| {
                let held = if asleep.contains(c.model.as_str()) {
                    0
                } else {
                    c.current
                };
                steps
                    .iter()
                    .find(|s| s.model == c.model)
                    .map_or(held, |s| usize::try_from(s.to).unwrap_or(held))
                    * c.gpus_per_replica
            })
            .sum();
        let target = format!("clusterqueue/{target}");
        steps.push(Step {
            from: cluster.get(&target).await?,
            to: i32::try_from(total.saturating_sub(serving))?,
            model: "batch".to_owned(),
            target,
        });
    }
    Ok((steps, stale))
}

async fn run_apply(
    advice: &advise::Advice,
    act: &Act,
    batch_quota: &[String],
    targets: &[String],
    journal: Option<&std::path::Path>,
) -> Result<bool> {
    let cluster = k8s::Deployments::new(&act.namespace).await?;
    let (steps, stale) = plan(advice, &cluster, batch_quota, targets).await?;
    execute(steps, &stale, &cluster, act, journal).await
}

async fn run_set(changes: &[String], act: &Act, journal: Option<&std::path::Path>) -> Result<bool> {
    let cluster = k8s::Deployments::new(&act.namespace).await?;
    let mut steps = Vec::new();
    for change in changes {
        let (target, value) = change
            .split_once('=')
            .context("expected <target>=<value>")?;
        steps.push(Step {
            from: cluster.get(target).await?,
            to: value
                .parse()
                .with_context(|| format!("{value} is not a whole number"))?,
            model: target.to_owned(),
            target: target.to_owned(),
        });
    }
    execute(steps, &[], &cluster, act, journal).await
}

/// p95 time to first token over the last `window` seconds; `None` with no traffic.
async fn p95(url: &str, matcher: &str, window: u64) -> Result<Option<f64>> {
    let query = format!(
        "histogram_quantile(0.95, sum by (le) (rate(vllm:time_to_first_token_seconds_bucket{{{matcher}}}[{window}s])))"
    );
    Ok(prom::instant(url, &query)
        .await?
        .first()
        .copied()
        .filter(|v| v.is_finite()))
}

async fn run_tune(
    target: &str,
    values: &[i32],
    matcher: &str,
    act: &Act,
    journal: Option<&std::path::Path>,
) -> Result<bool> {
    let cluster = k8s::Deployments::new(&act.namespace).await?;
    let start = cluster.get(target).await?;
    if !act.approve {
        let out = serde_json::json!({ "dry_run": true, "target": target, "current": start, "would_try": values });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(true);
    }
    let window = act.settle.max(60);
    let baseline = p95(&act.prom, matcher, window)
        .await?
        .context("no traffic to measure on: nothing was changed")?;
    let mut best = (start, baseline);
    let mut trials = vec![serde_json::json!({ "value": start, "p95_ttft": baseline })];
    let mut ok = true;
    let tried = async {
        for v in values.iter().copied().filter(|v| *v != start) {
            let _span = trace::span(
                "tokengrid.tune.trial",
                [opentelemetry::KeyValue::new(
                    "tokengrid.value",
                    i64::from(v),
                )],
            );
            cluster.set(target, v).await?;
            tokio::time::sleep(std::time::Duration::from_secs(act.settle)).await;
            let healthy = act.health().healthy().await? != apply::Health::Missed;
            let seen = p95(&act.prom, matcher, window).await?;
            trials.push(serde_json::json!({ "value": v, "p95_ttft": seen, "healthy": healthy }));
            if !healthy {
                ok = false;
                break;
            }
            if let Some(p) = seen.filter(|p| *p < best.1 * 0.95) {
                best = (v, p);
            }
        }
        anyhow::Ok(())
    }
    .await;
    // Whatever happened, never leave a trial value in place.
    let keep = if ok && tried.is_ok() { best.0 } else { start };
    cluster.set(target, keep).await?;
    tried?;
    let out = serde_json::json!({ "ok": ok, "target": target, "from": start, "kept": keep, "trials": trials });
    // Printed first, so the record exists somewhere if the journal is away.
    println!("{}", serde_json::to_string_pretty(&out)?);
    if let Some(path) = journal {
        journal::append(path, &out)
            .await
            .context(journal::Unrecorded)?;
    }
    Ok(ok)
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// The operator agent's hands: the planner, the cluster, verification, the journal.
struct ClusterHands<'a> {
    cluster: &'a k8s::Deployments,
    act: &'a Act,
    batch_quota: &'a [String],
    targets: &'a [String],
    journal: Option<&'a std::path::Path>,
    approve: bool,
    /// The engineer's load test, and where its curves go.
    measure_cmd: Option<&'a std::path::Path>,
    measure_job: Option<&'a std::path::Path>,
    curves: Option<&'a std::path::Path>,
    curves_configmap: Option<&'a str>,
    /// Load test windows, so later cycles do not read the test as demand.
    tested: &'a mut Vec<(i64, i64)>,
}

impl agent::Hands for ClusterHands<'_> {
    async fn plan(&mut self, advice: &advise::Advice) -> Result<Vec<Step>> {
        let (steps, _) = plan(advice, self.cluster, self.batch_quota, self.targets).await?;
        Ok(apply::ordered(steps))
    }

    async fn read(&mut self, target: &str) -> Result<i32> {
        self.cluster.get(target).await
    }

    async fn apply(&mut self, step: &Step) -> Result<agent::Applied> {
        apply_one(
            step,
            self.cluster,
            &self.act.health(),
            self.act.settle,
            self.approve,
        )
        .await
    }

    async fn latency(&mut self) -> Result<String> {
        Ok(serde_json::json!({
            "target_seconds": self.act.ttft,
            "p95_first_token_seconds": p95(&self.act.prom, "", 120).await?,
            "share_inside_target": prom::slo_share(&self.act.prom, &self.act.ttft, 120).await?,
            "share_required": self.act.min_share,
        })
        .to_string())
    }

    /// The last few journal entries, cut down to what was changed and how it went.
    async fn measure(&mut self, model: &str, gpu_type: &str) -> Result<String> {
        if self.measure_cmd.is_none() && self.measure_job.is_none() {
            bail!("the engineer configured no measurement");
        }
        if self.curves.is_none() && self.curves_configmap.is_none() {
            bail!(
                "a measurement needs somewhere to save its curve: --curves or --curves-configmap"
            );
        }
        if !self.approve {
            return Ok(format!(
                "dry run, not approved: would run the load test on {model} ({gpu_type})"
            ));
        }
        let start = now();
        // The agent may only name a pair the metrics show, and the names travel as
        // arguments or environment values, never through a shell or a template.
        let out = if let Some(job) = self.measure_job {
            let manifest = serde_json::from_slice(&std::fs::read(job)?)
                .with_context(|| format!("{} is not JSON", job.display()))?;
            let env = [("TOKENGRID_MODEL", model), ("TOKENGRID_GPU_TYPE", gpu_type)];
            let log = self
                .cluster
                .run_job(manifest, &env, std::time::Duration::from_mins(30))
                .await;
            self.tested.push((start, now()));
            log.context("the load test failed")?.into_bytes()
        } else if let Some(cmd) = self.measure_cmd {
            // ponytail: blocks this single-purpose process for the length of the test.
            let out = std::process::Command::new(cmd)
                .args([model, gpu_type])
                .output()
                .with_context(|| format!("running {}", cmd.display()))?;
            self.tested.push((start, now()));
            if !out.status.success() {
                bail!(
                    "the load test failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                        .lines()
                        .last()
                        .unwrap_or("no output")
                );
            }
            out.stdout
        } else {
            bail!(
                "the engineer configured no measurement: it needs --measure-cmd or --measure-job"
            );
        };
        let curve: curve::Curve = serde_json::from_slice(&out)
            .context("the measurement command must print one capacity curve as JSON")?;
        ensure!(
            curve.model == model && curve.gpu_type == gpu_type,
            "the measurement command returned a curve for {} on {}",
            curve.model,
            curve.gpu_type
        );
        let name: String = format!("{model}-{gpu_type}")
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        if let Some(map) = self.curves_configmap {
            self.cluster
                .put_config(map, &format!("{name}.json"), &String::from_utf8_lossy(&out))
                .await?;
        } else if let Some(dir) = self.curves {
            std::fs::write(dir.join(format!("{name}.json")), &out)?;
        }
        Ok(serde_json::json!({
            "capacity_tokens_per_sec": curve.capacity_tokens_per_sec,
            "lower_bound": curve.lower_bound,
            "note": "saved; advice uses it from the next run",
        })
        .to_string())
    }

    async fn status(&mut self, target: &str) -> Result<String> {
        Ok(self.cluster.status(target).await?.to_string())
    }

    async fn providers(&mut self) -> Result<String> {
        Ok(serde_json::to_string(
            &prom::providers(&self.act.prom, 60).await?,
        )?)
    }

    async fn checks(&mut self) -> Result<String> {
        Ok(serde_json::to_string(
            &checks(&self.act.prom, &self.act.ttft, Some(&self.act.namespace)).await,
        )?)
    }

    async fn history(&mut self) -> Result<String> {
        history(self.journal).await
    }
}

/// One change through the apply loop, as the agent sees it.
async fn apply_one(
    step: &Step,
    cluster: &k8s::Deployments,
    health: &PromHealth<'_>,
    settle: u64,
    approve: bool,
) -> Result<agent::Applied> {
    if !approve {
        return Ok(agent::Applied::DryRun);
    }
    let (log, ok) = apply::run(
        std::slice::from_ref(step),
        cluster,
        health,
        std::time::Duration::from_secs(settle),
    )
    .await?;
    Ok(log
        .into_iter()
        .find_map(|e| match e {
            apply::Event::Stale { found, .. } => Some(agent::Applied::Stale { found }),
            apply::Event::RolledBack { reason, .. } => Some(agent::Applied::RolledBack { reason }),
            apply::Event::Verified {
                no_traffic: true, ..
            } => Some(agent::Applied::VerifiedNoTraffic),
            _ => None,
        })
        .unwrap_or(if ok {
            agent::Applied::Verified
        } else {
            agent::Applied::RolledBack {
                reason: "verification failed".to_owned(),
            }
        }))
}

/// One cluster of a fleet run.
struct Site {
    name: String,
    cluster: k8s::Deployments,
    prom: String,
}

/// The operator's hands across clusters. A target is `CLUSTER:TARGET`.
struct FleetHands<'a> {
    sites: &'a [Site],
    cli: &'a Cli,
    hours: f64,
    ttft: &'a str,
    min_share: f64,
    settle: u64,
    prices: Option<&'a std::path::Path>,
    /// (cluster, gateway name, model)
    gateway: Option<(&'a str, &'a str, &'a str)>,
    approve: bool,
}

impl FleetHands<'_> {
    fn site<'t>(&self, target: &'t str) -> Result<(&Site, &'t str)> {
        let (name, rest) = target
            .split_once(':')
            .with_context(|| format!("{target} names no cluster"))?;
        let site = self
            .sites
            .iter()
            .find(|s| s.name == name)
            .with_context(|| format!("no cluster named {name}"))?;
        Ok((site, rest))
    }
}

impl agent::Hands for FleetHands<'_> {
    /// Placement, as steps in rollout order: grow where traffic is going, move the
    /// traffic, then shrink behind it.
    async fn plan(&mut self, advice: &advise::Advice) -> Result<Vec<Step>> {
        let urls: Vec<String> = self
            .sites
            .iter()
            .map(|s| format!("{}={}", s.name, s.prom))
            .collect();
        let samples = drop_windows(
            prom::samples(&urls, self.hours, self.ttft).await?,
            &self.cli.exclude_window,
        );
        let placed = placement(&samples, self.cli, self.prices, advice.headroom)?;
        let (mut grow, mut shrink, mut route) = (Vec::new(), Vec::new(), Vec::new());
        for site in self.sites {
            let Some(advice) = placed.clusters.get(&site.name) else {
                continue;
            };
            for mut step in plan(advice, &site.cluster, &[], &[]).await?.0 {
                step.target = format!("{}:{}", site.name, step.target);
                if step.to > step.from {
                    grow.push(step);
                } else {
                    shrink.push(step);
                }
            }
        }
        if let Some((at, name, model)) = self.gateway
            && let Some(shares) = placed.weights.get(model)
        {
            let (site, _) = self.site(&format!("{at}:"))?;
            for (cluster, share) in shares {
                let target = k8s::weight_target(name, cluster);
                let from = site.cluster.get(&target).await?;
                let to = i32::try_from(*share).unwrap_or(100);
                if from != to {
                    route.push(Step {
                        target: format!("{at}:{target}"),
                        model: model.to_owned(),
                        from,
                        to,
                    });
                }
            }
            // Raise a route before lowering the other, so the weights never sum to zero.
            route.sort_by_key(|s| s.to < s.from);
        }
        grow.extend(route);
        grow.extend(shrink);
        Ok(grow)
    }

    async fn read(&mut self, target: &str) -> Result<i32> {
        let (site, rest) = self.site(target)?;
        site.cluster.get(rest).await
    }

    async fn apply(&mut self, step: &Step) -> Result<agent::Applied> {
        let (site, rest) = self.site(&step.target)?;
        let local = Step {
            target: rest.to_owned(),
            ..step.clone()
        };
        let health = PromHealth {
            url: &site.prom,
            le: self.ttft,
            window: self.settle.max(60),
            min_share: self.min_share,
        };
        apply_one(&local, &site.cluster, &health, self.settle, self.approve).await
    }

    async fn latency(&mut self) -> Result<String> {
        let mut all = serde_json::Map::new();
        for site in self.sites {
            all.insert(
                site.name.clone(),
                serde_json::json!({
                    "target_seconds": self.ttft,
                    "p95_first_token_seconds": p95(&site.prom, "", 120).await?,
                    "share_inside_target": prom::slo_share(&site.prom, self.ttft, 120).await?,
                    "share_required": self.min_share,
                }),
            );
        }
        Ok(serde_json::Value::Object(all).to_string())
    }

    async fn status(&mut self, target: &str) -> Result<String> {
        let (site, rest) = self.site(target)?;
        Ok(site.cluster.status(rest).await?.to_string())
    }

    async fn providers(&mut self) -> Result<String> {
        let mut all = serde_json::Map::new();
        for site in self.sites {
            all.insert(
                site.name.clone(),
                serde_json::to_value(prom::providers(&site.prom, 60).await?)?,
            );
        }
        Ok(serde_json::Value::Object(all).to_string())
    }

    async fn history(&mut self) -> Result<String> {
        history(self.cli.journal.as_deref()).await
    }
}

/// What earlier runs did, from the journal, for the agent.
async fn history(journal: Option<&std::path::Path>) -> Result<String> {
    let Some(path) = journal else {
        return Ok("[]".to_owned());
    };
    let recent: Vec<serde_json::Value> = journal::recent(path, 8)
        .await?
        .iter()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .map(|mut v| {
            let entry = v["entry"].take();
            let op = &entry["operate"];
            if op.is_object() {
                serde_json::json!({ "ts": v["ts"], "goal": op["goal"], "changes": op["changes"],
                    "report": op["finish"]["summary"], "goal_met": op["finish"]["goal_met"] })
            } else {
                serde_json::json!({ "ts": v["ts"], "ok": entry["ok"], "dry_run": entry["dry_run"],
                    "events": entry["events"], "steps": entry["steps"] })
            }
        })
        .collect();
    Ok(serde_json::to_string(&recent)?.chars().take(6000).collect())
}

/// `TARGET=MIN..MAX`
fn range(s: &str) -> Result<(String, i32, i32)> {
    let parsed = s.split_once('=').and_then(|(target, r)| {
        let (lo, hi) = r.split_once("..")?;
        Some((target.to_owned(), lo.parse().ok()?, hi.parse().ok()?))
    });
    let (target, lo, hi) =
        parsed.with_context(|| format!("--allow expects <target>=<min>..<max>, got {s}"))?;
    anyhow::ensure!(
        0 <= lo && lo <= hi,
        "--allow {s}: the range must not be negative, and min must not exceed max"
    );
    Ok((target, lo, hi))
}

fn show_entry(e: &agent::Entry) {
    match e {
        agent::Entry::Say { text } => eprintln!("\n{text}"),
        agent::Entry::Call { tool, input } => eprintln!("  → {tool} {input}"),
        agent::Entry::Result { ok, output, .. } => {
            let line: String = output.chars().take(160).collect();
            eprintln!("  {} {line}", if *ok { "✓" } else { "✗" });
        }
    }
}

/// The site controller. Returns only on `once`, or when a change could not be undone.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn run_loop(
    cli: &Cli,
    hours: f64,
    interval: u64,
    once: bool,
    (react_every, react_max, wake_on): (u64, i32, &[String]),
    max_changes: usize,
    batch_quota: &[String],
    targets: &[String],
    act: &Act,
) -> Result<bool> {
    let cluster = k8s::Deployments::new(&act.namespace).await?;
    let curves = cli
        .curves
        .as_deref()
        .map(curve::load_dir)
        .transpose()?
        .unwrap_or_default();
    let client = cli.agent.then(claude).transpose()?;
    let mut acting = act.approve;
    let mut react_base = std::collections::BTreeMap::new();
    loop {
        let cycle = trace::span("tokengrid.cycle", []);
        let read = async {
            let samples = prom::samples(std::slice::from_ref(&act.prom), hours, &act.ttft).await?;
            let samples = drop_windows(samples, &cli.exclude_window);
            let advice = match &client {
                None => advise::advise_with(&samples, &curves, cli.headroom, forecast(cli)),
                Some(client) => {
                    let evidence = agent::Evidence {
                        samples: &samples,
                        curves: &curves,
                        light: cli.light,
                        forecast: forecast(cli),
                    };
                    let mut outcome = agent::run(client, &evidence, limits(cli)).await?;
                    let advice = outcome.advice.take();
                    if let Some(path) = cli.journal.as_deref() {
                        journal::append(path, &serde_json::json!({ "agent": &outcome })).await?;
                    }
                    eprintln!(
                        "agent: {}",
                        outcome
                            .proposal
                            .as_ref()
                            .map_or(outcome.said.as_str(), |p| p.summary.as_str())
                    );
                    // No checked proposal, no change.
                    advice.with_context(|| {
                        format!("the agent made no proposal ({})", outcome.stopped)
                    })?
                }
            };
            plan(&advice, &cluster, batch_quota, targets).await
        };
        let mut ok = true;
        match read.await {
            // Nothing was changed, so the next cycle can simply try again.
            Err(e) if !once => eprintln!("cycle skipped: {e:#}"),
            Err(e) => return Err(e),
            Ok((steps, stale)) => {
                let steps = apply::ordered(steps);
                if steps.is_empty() {
                    eprintln!("nothing to change");
                } else {
                    let go = acting && steps.len() <= max_changes;
                    if acting && !go {
                        eprintln!(
                            "{} changes exceed --max-changes {max_changes}: proposing only",
                            steps.len()
                        );
                    }
                    ok = execute_as(steps, &stale, &cluster, act, go, cli.journal.as_deref())
                        .await?;
                    if !ok {
                        // A rollback means the advice was wrong; repeating it would flap.
                        eprintln!("a change was rolled back: proposing only from here on");
                        acting = false;
                    }
                }
            }
        }
        if once {
            return Ok(ok);
        }
        drop(cycle);
        if react_every == 0 {
            tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
            continue;
        }
        let until = std::time::Instant::now() + std::time::Duration::from_secs(interval);
        let mut reacted = std::collections::BTreeSet::new();
        while std::time::Instant::now() < until {
            tokio::time::sleep(std::time::Duration::from_secs(react_every)).await;
            match react(
                &cluster,
                act,
                wake_on,
                (&mut reacted, &mut react_base, react_max),
                acting,
                cli.journal.as_deref(),
            )
            .await
            {
                Ok(true) => {}
                Ok(false) => {
                    eprintln!("a change was rolled back: proposing only from here on");
                    acting = false;
                }
                Err(e) if e.downcast_ref::<journal::Unrecorded>().is_some() => {
                    eprintln!("{e:#}: proposing only from here on");
                    acting = false;
                }
                Err(e) => eprintln!("reaction skipped: {e:#}"),
            }
        }
    }
}

/// A `PodMonitor` that scrapes one model server's `/metrics`.
fn podmonitor(namespace: &str, m: &k8s::ModelServer) -> String {
    let labels: Vec<String> = m
        .labels
        .iter()
        .map(|(k, v)| format!("{k}: {v:?}"))
        .collect();
    let port = m.port_name.as_ref().map_or_else(
        // An unnamed port: needs a Prometheus Operator recent enough for portNumber.
        || format!("portNumber: {}", m.port),
        |name| format!("port: {name}"),
    );
    format!(
        "# Written by `tokengrid onboard`. Review before applying.\napiVersion: monitoring.coreos.com/v1\nkind: PodMonitor\nmetadata:\n  name: {name}\n  namespace: {namespace}\nspec:\n  selector:\n    matchLabels: {{ {labels} }}\n  podMetricsEndpoints:\n    - {port}\n      path: /metrics\n      interval: 15s\n",
        name = m.name,
        labels = labels.join(", "),
    )
}

/// Requests waiting in a model server's queue for a whole half minute.
const Q_QUEUED: &str = "sum by (pod) (min_over_time(vllm:num_requests_waiting[30s])) > 0";

/// Adding capacity cannot be what hurts latency, and under a surge latency is
/// already off target: a reactive scale-up is judged on readiness alone.
struct ReadyOnly;
impl Verifier for ReadyOnly {
    async fn healthy(&self) -> Result<apply::Health> {
        Ok(apply::Health::Met)
    }
}

/// Whether the fast path may add a replica to `target`, now at `from`: at most
/// `max_extra` above the lowest count it has found there.
fn may_react(
    base: &mut std::collections::BTreeMap<String, i32>,
    target: &str,
    from: i32,
    max_extra: i32,
) -> bool {
    let floor = base.entry(target.to_owned()).or_insert(from);
    *floor = (*floor).min(from);
    from - *floor < max_extra
}

/// The fast path between cycles: one more replica where requests queue, and a wake
/// for each `--wake-on` target whose query fires. Each target once per cycle.
async fn react(
    cluster: &k8s::Deployments,
    act: &Act,
    wake_on: &[String],
    (reacted, base, max_extra): (
        &mut std::collections::BTreeSet<String>,
        &mut std::collections::BTreeMap<String, i32>,
        i32,
    ),
    approve: bool,
    journal: Option<&std::path::Path>,
) -> Result<bool> {
    let mut steps: Vec<Step> = Vec::new();
    for (labels, _) in prom::instant_series(&act.prom, Q_QUEUED).await? {
        let Some(pod) = labels.get("pod") else {
            continue;
        };
        let Some(target) = cluster.owner_of(pod).await? else {
            continue;
        };
        if steps.iter().all(|s| s.target != target) && !reacted.contains(&target) {
            // An autoscaler owns these replicas and is already reacting: adding one
            // here would only be undone. Move its bounds with hpa/ or keda/ targets.
            if cluster.autoscaled(&target).await {
                continue;
            }
            let from = cluster.get(&target).await?;
            // Pods that are ready and still queueing would otherwise gain a replica
            // every cycle for as long as the regular cycle does not scale back.
            if !may_react(base, &target, from, max_extra) {
                eprintln!("{target} is queueing but --react-max {max_extra} is reached");
                reacted.insert(target);
                continue;
            }
            steps.push(Step {
                model: target.clone(),
                target,
                from,
                to: from + 1,
            });
        }
    }
    for spec in wake_on {
        let (target, query) = spec.split_once('=').context("--wake-on is TARGET=PROMQL")?;
        if reacted.contains(target) || cluster.get(target).await? != 0 {
            continue;
        }
        if prom::instant(&act.prom, query)
            .await?
            .iter()
            .any(|v| *v > 0.0)
        {
            steps.push(Step {
                target: target.to_owned(),
                model: target.to_owned(),
                from: 0,
                to: 1,
            });
        }
    }
    if steps.is_empty() {
        return Ok(true);
    }
    reacted.extend(steps.iter().map(|s| s.target.clone()));
    let (out, ok) = if approve {
        let settle = std::time::Duration::from_secs(act.settle);
        let (log, ok) = apply::run(&steps, cluster, &ReadyOnly, settle).await?;
        (
            serde_json::json!({ "ok": ok, "reaction": true, "namespace": act.namespace, "events": log }),
            ok,
        )
    } else {
        (
            serde_json::json!({ "dry_run": true, "reaction": true, "namespace": act.namespace, "steps": steps }),
            true,
        )
    };
    // Printed first, so the record exists somewhere if the journal is away.
    println!("{}", serde_json::to_string_pretty(&out)?);
    if let Some(path) = journal {
        journal::append(path, &out)
            .await
            .context(journal::Unrecorded)?;
    }
    Ok(ok)
}

fn claude() -> Result<anthropic::Client> {
    anthropic::Client::from_env()
        .context("no Claude API credentials: run `ant auth login` or set ANTHROPIC_API_KEY")
}

fn limits(cli: &Cli) -> agent::Limits {
    agent::Limits {
        max_turns: cli.agent_max_turns,
        max_total_tokens: cli.agent_max_tokens,
    }
}

fn forecast(cli: &Cli) -> Option<Forecast> {
    cli.forecast_mins.map(|m| Forecast {
        horizon_secs: m * 60,
        season_secs: cli.season_mins.map(|m| m * 60),
        quantile: cli.forecast_quantile,
    })
}

fn run_place(
    samples: &[Sample],
    cli: &Cli,
    prices: Option<&std::path::Path>,
    out: Option<&std::path::Path>,
) -> Result<()> {
    let placed = placement(samples, cli, prices, cli.headroom)?;
    write_placement(&placed, out)
}

/// Placement from the configured curves and a prices file.
fn placement(
    samples: &[Sample],
    cli: &Cli,
    prices: Option<&std::path::Path>,
    headroom: f64,
) -> Result<place::Placement> {
    let curves = cli
        .curves
        .as_deref()
        .map(curve::load_dir)
        .transpose()?
        .unwrap_or_default();
    let prices: std::collections::BTreeMap<String, buy::Price> = prices
        .map(|p| read_json(p, "a prices file"))
        .transpose()?
        .unwrap_or_default();
    let prices = prices
        .into_iter()
        .map(|(k, v)| (k, v.reserved_hourly))
        .collect();
    Ok(place::place(
        samples,
        &curves,
        &prices,
        headroom,
        forecast(cli),
        cli.survive_loss,
    ))
}

fn write_placement(placed: &place::Placement, out: Option<&std::path::Path>) -> Result<()> {
    if let Some(dir) = out {
        std::fs::create_dir_all(dir)?;
        for (cluster, advice) in &placed.clusters {
            let name = if cluster.is_empty() {
                "cluster"
            } else {
                cluster
            };
            std::fs::write(
                dir.join(format!("{name}.json")),
                serde_json::to_string_pretty(advice)?,
            )?;
        }
    }
    println!("{}", serde_json::to_string_pretty(placed)?);
    Ok(())
}

/// A `kubectl port-forward` that lasts as long as this value.
struct Forward(std::process::Child, String);

impl Drop for Forward {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Reach a Service inside the cluster from here: the local URL, and the forward to keep.
/// `kubectl` does it, so whatever signs the user in to the cluster works unchanged.
fn forward(namespace: &str, service: &str, port: i32) -> Result<(String, Forward)> {
    use std::io::BufRead as _;
    let mut child = std::process::Command::new("kubectl")
        .args(["-n", namespace, "port-forward"])
        .arg(format!("svc/{service}"))
        .arg(format!(":{port}"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("kubectl is needed to reach a Prometheus inside the cluster; or pass --url")?;
    let out = child.stdout.take().context("no output from kubectl")?;
    let forward = Forward(
        child,
        format!("kubectl -n {namespace} port-forward svc/{service} 9090:{port} &"),
    );
    // Read on a thread: a kubectl that cannot reach the cluster prints nothing, and a
    // plain read would wait on it for ever. After the first line the thread keeps
    // reading, so kubectl never blocks on a full pipe (it prints a line per connection).
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut lines = std::io::BufReader::new(out).lines();
        let _ = tx.send(lines.next().and_then(Result::ok).unwrap_or_default());
        lines.for_each(drop);
    });
    // "Forwarding from 127.0.0.1:53817 -> 9090"
    let first = rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .with_context(|| {
            format!("kubectl did not answer in 20 s forwarding to svc/{service} in {namespace}; pass --url")
        })?;
    let local = first
        .split("127.0.0.1:")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .with_context(|| {
            format!("kubectl could not forward to svc/{service} in {namespace}; pass --url")
        })?
        .to_owned();
    Ok((format!("http://127.0.0.1:{local}"), forward))
}

/// Where the Prometheus and the model servers are: what the flags say, else what the cluster
/// shows, else what the person answers. The forward, if one was opened, lives with the result.
async fn locate(
    url: Option<&str>,
    namespace: Option<&str>,
) -> Result<(String, String, Option<Forward>)> {
    let ask = |question: &str, default: &str| -> Result<String> {
        eprint!("{question} [{default}]: ");
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        Ok(if line.trim().is_empty() {
            default.to_owned()
        } else {
            line.trim().to_owned()
        })
    };
    let found = if url.is_some() && namespace.is_some() {
        None
    } else {
        k8s::discover().await.ok()
    };
    let mut kept = None;
    let url = match (url, found.as_ref().and_then(|f| f.prometheus.first())) {
        (Some(u), _) => u.to_owned(),
        (None, Some((ns, service, port))) => {
            let (local, forward) = forward(ns, service, *port)?;
            println!(
                "Found Prometheus: service {service} in namespace {ns}. Connected at {local}."
            );
            let others = found.as_ref().map_or(0, |f| f.prometheus.len() - 1);
            if others > 0 {
                println!("  ({others} more looked like a Prometheus; choose one with --url)");
            }
            kept = Some(forward);
            local
        }
        (None, None) => ask("Prometheus URL", "http://127.0.0.1:9090")?,
    };
    let namespace = match (
        namespace,
        found.as_ref().and_then(|f| f.model_namespaces.first()),
    ) {
        (Some(n), _) => n.to_owned(),
        (None, Some((ns, n))) => {
            println!("Found {n} model server(s) in namespace {ns}.");
            ns.clone()
        }
        (None, None) => ask("Namespace your model servers run in (blank to skip)", "")?,
    };
    Ok((url, namespace, kept))
}

/// After a first run a person can simply talk to it. Read-only: `ask` has no tool that writes.
async fn converse(
    cli: &Cli,
    samples: &[Sample],
    known: &[curve::Curve],
    url: &str,
    namespace: &str,
) -> Result<()> {
    let Ok(client) = claude() else {
        println!(
            "\n4. To ask it questions in plain words: `ant auth login` (or set ANTHROPIC_API_KEY), then run start again."
        );
        return Ok(());
    };
    println!("\n4. Ask it anything. It can read, not change. An empty line leaves.\n");
    let evidence = agent::Evidence {
        samples,
        curves: known,
        light: cli.light,
        forecast: forecast(cli),
    };
    // The model knows the fleet from its tools; the command forms it has to be told.
    let forms = format!(
        "Command forms, to quote exactly with the model and GPU type filled in:\n\
         measure a model: tokengrid curve <sweep dir> --model <model> --gpu-type <gpu type> > curves/<name>.json (lab/sweep.sh runs the load test that makes the sweep dir)\n\
         where the hours go: tokengrid prom --url {url} --hours 24\n\
         propose replicas: tokengrid --advise curves/ prom --url {url} --hours 24 > advice.json\n\
         show the plan without changing anything: tokengrid apply advice.json --namespace {namespace} --prom {url}"
    );
    let mut question = format!(
        "This is the engineer's first run. In at most six short lines: where the reserved GPU-hours are going, the single most useful first action, and the command for it. Never suggest --approve.\n\n{forms}"
    );
    loop {
        match agent::ask(&client, &evidence, &question, limits(cli)).await {
            Ok(answer) => println!("{}\n", answer.text.trim()),
            Err(e) => println!("(no answer: {e:#})\n"),
        }
        eprint!("you> ");
        question.clear();
        std::io::stdin().read_line(&mut question)?;
        if question.trim().is_empty() {
            return Ok(());
        }
    }
}

/// Guided first run. It finds the Prometheus and the model servers itself; flags override
/// what it finds, and it asks only for what it could not find.
async fn start(
    url: Option<&str>,
    namespace: Option<&str>,
    ttft: Option<&str>,
    cli: &Cli,
) -> Result<bool> {
    let curves = cli.curves.as_deref();
    let (url, namespace, kept) = locate(url, namespace).await?;
    let ttft = ttft.unwrap_or("1.0").to_owned();
    println!("\n1. Checking what Tokengrid needs\n");
    if !doctor(
        &url,
        &ttft,
        Some(namespace.as_str()).filter(|n| !n.is_empty()),
    )
    .await
    {
        println!("\nFix the FAIL lines, then run start again.");
        return Ok(false);
    }
    println!("\n2. What is running (last hour)\n");
    let samples = prom::samples(std::slice::from_ref(&url), 1.0, &ttft).await?;
    let known = curves.map(curve::load_dir).transpose()?.unwrap_or_default();
    let advice = advise::advise(&samples, &known, 0.2);
    println!("  {:<28}{:<26}{:>5}  capacity", "model", "GPU type", "GPUs");
    for c in &advice.changes {
        let measured = c
            .capacity_tokens_per_sec
            .map_or("not measured".to_owned(), |v| {
                format!("{v:.0} tokens/s per replica")
            });
        println!(
            "  {:<28}{:<26}{:>5}  {measured}",
            c.model, c.gpu_type, c.current
        );
    }
    let report = analyse(&samples, cli.light);
    if report.gpu_hours > 0.0 {
        let working = report.hours.get(&Bucket::Working).copied().unwrap_or(0.0);
        println!(
            "\n  {:.0}% of the {:.1} reserved GPU-hours in the last hour did no work.",
            100.0 * (1.0 - working / report.gpu_hours),
            report.gpu_hours
        );
    }
    let dir = curves.map_or("curves".to_owned(), |c| c.display().to_string());
    // A connection this run opened closes with it: the commands name one that lasts.
    let shown = if let Some(forward) = &kept {
        println!(
            "\n3. Your commands, in order\n\n  # reach Prometheus from here\n  {}\n",
            forward.1
        );
        "http://127.0.0.1:9090"
    } else {
        println!("\n3. Your commands, in order\n");
        url.as_str()
    };
    println!(
        "  # where the GPU-hours go\n  tokengrid prom --url {shown} --hours 24 --ttft {ttft}\n"
    );
    for c in advice
        .changes
        .iter()
        .filter(|c| c.capacity_tokens_per_sec.is_none())
    {
        let file = c.model.replace('/', "-");
        println!(
            "  # measure {} on {} (lab/sweep.sh shows the load test)\n  tokengrid curve <sweep dir> --model {} --gpu-type {} --ttft {ttft} > {dir}/{file}.json\n",
            c.model, c.gpu_type, c.model, c.gpu_type
        );
    }
    println!(
        "  # proposed replica counts, then check them against a longer window\n  tokengrid --advise {dir} prom --url {shown} --hours 24 --ttft {ttft} > advice.json\n  tokengrid --replay advice.json prom --url {shown} --hours 168 --ttft {ttft}\n"
    );
    if namespace.is_empty() {
        println!("  # to apply, run start again with --namespace");
    } else {
        println!(
            "  # the plan, then the same with --approve to apply it\n  tokengrid apply advice.json --namespace {namespace} --prom {shown} --ttft {ttft} --journal journal.jsonl\n\n  # or let it run: propose every five minutes, apply with --approve\n  tokengrid --curves {dir} --forecast-mins 30 --journal journal.jsonl run --namespace {namespace} --prom {shown} --ttft {ttft}"
        );
    }
    if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        converse(cli, &samples, &known, shown, &namespace).await?;
    }
    Ok(true)
}

async fn run_route(
    routes: &std::path::Path,
    demand_tpm: f64,
    headroom: f64,
    max_error_rate: f64,
    gateway: Option<(&str, &Act)>,
    journal: Option<&std::path::Path>,
) -> Result<bool> {
    let routes: Vec<gateway::Route> = read_json(routes, "a routes file")?;
    let split = gateway::split(demand_tpm, &routes, headroom, max_error_rate);
    let Some((gateway, act)) = gateway else {
        println!("{}", serde_json::to_string_pretty(&split)?);
        return Ok(true);
    };
    if split.shares.iter().all(|s| s.weight == 0) {
        anyhow::bail!("no usable route: refusing to set every weight to zero");
    }
    let cluster = k8s::Deployments::new(&act.namespace).await?;
    let mut steps = Vec::new();
    for share in &split.shares {
        let target = k8s::weight_target(gateway, &share.name);
        steps.push(Step {
            from: cluster.get(&target).await?,
            to: i32::try_from(share.weight)?,
            model: share.name.clone(),
            target,
        });
    }
    execute(steps, &[], &cluster, act, journal).await
}

/// One check of what Tokengrid needs: for a person (`doctor`) or the agent.
#[derive(serde::Serialize)]
struct Check {
    name: String,
    required: bool,
    ok: bool,
    /// What to do about it; empty when it passed.
    fix: String,
}

/// One line per check; returns whether every required check passed.
async fn doctor(url: &str, ttft: &str, namespace: Option<&str>) -> bool {
    let all = checks(url, ttft, namespace).await;
    for c in &all {
        let mark = match (c.ok, c.required) {
            (true, _) => "ok  ",
            (false, true) => "FAIL",
            (false, false) => "skip",
        };
        let detail = if c.ok {
            String::new()
        } else {
            format!("  -> {}", c.fix)
        };
        println!("[{mark}] {}{detail}", c.name);
    }
    all.iter().all(|c| c.ok || !c.required)
}

async fn checks(url: &str, ttft: &str, namespace: Option<&str>) -> Vec<Check> {
    let count = async |query: String| {
        prom::instant(url, &query)
            .await
            .map(|v| v.first().copied().unwrap_or(0.0))
    };
    let mut all = Vec::new();
    let mut line = |required: bool, name: &str, result: Result<bool>, fix: &str| {
        all.push(Check {
            name: name.to_owned(),
            required,
            ok: matches!(result, Ok(true)),
            fix: match &result {
                Ok(true) => String::new(),
                Ok(false) => fix.to_owned(),
                Err(e) => format!("{e:#}. {fix}"),
            },
        });
    };
    line(
        true,
        "Prometheus answers",
        count("vector(1)".into()).await.map(|v| v > 0.0),
        "check --url, and set PROM_TOKEN if it needs a bearer token",
    );
    let gpu_query = prom::gpu_query();
    line(
        true,
        &format!("GPU metrics: series from `{gpu_query}`"),
        count(format!("count({gpu_query})")).await.map(|v| v > 0.0),
        "no series: have Prometheus scrape your GPU exporter (deploy/monitoring/README.md), or pick --gpu-vendor or --gpu-query",
    );
    let server = prom::model_server_name();
    line(
        true,
        &format!("model server metrics ({server})"),
        count("count(vllm:num_requests_running)".into())
            .await
            .map(|v| v > 0.0),
        &format!(
            "have Prometheus scrape each {server} pod's /metrics (deploy/monitoring/vllm-podmonitor.yaml)"
        ),
    );
    // Name the bounds that do exist, so the fix is a value to paste.
    let mut found = Vec::new();
    for le in ["0.1", "0.25", "0.5", "0.75", "1.0", "2.5", "5.0"] {
        if count(format!(
            "count(vllm:time_to_first_token_seconds_bucket{{le=\"{le}\"}})"
        ))
        .await
        .is_ok_and(|v| v > 0.0)
        {
            found.push(le);
        }
    }
    let bounds = if found.is_empty() {
        format!("pick a --ttft that is one of {server}'s histogram bounds, such as 0.5 or 1.0")
    } else {
        format!(
            "use one of the bounds this fleet has: --ttft {}",
            found.join(", ")
        )
    };
    line(
        true,
        &format!("first-token histogram has a {ttft}s bucket"),
        count(format!(
            "count(vllm:time_to_first_token_seconds_bucket{{le=\"{ttft}\"}})"
        ))
        .await
        .map(|v| v > 0.0),
        &bounds,
    );
    if let Some(ns) = namespace {
        let reach = async {
            let cluster = k8s::Deployments::new(ns).await?;
            cluster.can_list().await?;
            Ok(true)
        };
        line(
            false,
            &format!("can read Deployments in namespace {ns} (needed for apply)"),
            reach.await,
            "set KUBECONFIG to a context allowed to read and scale Deployments there",
        );
    }
    let key = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"]
        .iter()
        .any(|k| std::env::var(k).is_ok_and(|v| !v.is_empty()));
    line(
        false,
        "Claude API credentials in the environment (needed for --agent)",
        Ok(key),
        "run `ant auth login` or set ANTHROPIC_API_KEY",
    );
    all
}

fn show(r: &Report) {
    println!("reserved GPU-hours observed: {:.1}", r.gpu_hours);
    println!(
        "tokens within first-token target per GPU-hour: {:.0}\n",
        r.slo_tokens_per_gpu_hour
    );
    for b in Bucket::ALL {
        let h = r.hours.get(&b).copied().unwrap_or(0.0);
        let share = if r.gpu_hours > 0.0 {
            h / r.gpu_hours
        } else {
            0.0
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let bar = "#".repeat((share * 40.0).round() as usize);
        println!(
            "  {:<14}{h:>8.1} h {:>4.0}%  {bar}",
            b.label(),
            share * 100.0
        );
    }
    println!("\nby GPU type (tokens within target per GPU-hour):");
    for (k, v) in &r.by_gpu_type {
        println!("  {k:<28}{v:>12.0}");
    }
    if !r.by_cluster.is_empty() {
        println!("\nby cluster (GPU-hours, share working, tokens within target per GPU-hour):");
        for (k, (h, working, per)) in &r.by_cluster {
            println!("  {k:<20}{h:>8.1} h {:>4.0}% {per:>12.0}", working * 100.0);
        }
    }
    if !r.cold_models.is_empty() {
        println!("\nmodels holding GPUs while serving nothing (GPU-hours):");
        for (m, h) in &r.cold_models {
            println!("  {m:<28}{h:>8.1}");
        }
    }
    if r.ttft_unknown_rows > 0 {
        println!(
            "\nnote: {} rows had no latency data and were counted as within target",
            r.ttft_unknown_rows
        );
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &std::path::Path, what: &str) -> Result<T> {
    let body =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    serde_json::from_str(&body).with_context(|| format!("{} is not {what}", path.display()))
}

impl Source {
    fn name(&self) -> &'static str {
        match self {
            Self::Prom { .. } => "prom",
            Self::Csv { .. } => "csv",
            Self::Demo => "demo",
            Self::Curve { .. } => "curve",
            Self::Apply { .. } => "apply",
            Self::Set { .. } => "set",
            Self::Tune { .. } => "tune",
            Self::Run { .. } => "run",
            Self::Place { .. } => "place",
            Self::Start { .. } => "start",
            Self::Ask { .. } => "ask",
            Self::Operate { .. } => "operate",
            Self::Investigate { .. } => "investigate",
            Self::OperateFleet { .. } => "operate-fleet",
            Self::Route { .. } => "route",
            Self::Journal { .. } => "journal",
            Self::Mcp { .. } => "mcp",
            Self::Doctor { .. } => "doctor",
            Self::Onboard { .. } => "onboard",
            Self::Providers { .. } => "providers",
        }
    }
}

fn main() -> Result<std::process::ExitCode> {
    let cli = Cli::parse();
    prom::set_gpu_query(prom::choose_gpu_query(
        cli.gpu_query.as_deref(),
        cli.gpu_vendor,
    )?);
    prom::set_model_server(cli.model_server);
    // Before the runtime: the trace exporter owns a blocking HTTP client.
    let exporter = trace::init()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let code = runtime.block_on(async {
        let _span = trace::span(format!("tokengrid {}", cli.source.name()), []);
        let code = run(&cli).await;
        trace::set(
            "tokengrid.exit_code",
            i64::from(*code.as_ref().unwrap_or(&1)),
        );
        code
    });
    drop(runtime);
    exporter.flush();
    Ok(std::process::ExitCode::from(code?))
}

/// Runs one command. The value is the process exit code: 2 a change was rolled
/// back, 3 the agent made no proposal, 4 replay found a regression.
#[allow(clippy::too_many_lines)]
async fn run(cli: &Cli) -> Result<u8> {
    journal::set_replicas(cli.journal_replicas.into());
    let journal = cli.journal.as_deref();
    let code = |ok: bool, failed: u8| if ok { 0 } else { failed };
    let samples: Vec<Sample> = match &cli.source {
        Source::Curve {
            dir,
            model,
            gpu_type,
            ttft,
        } => {
            let c = curve::fit(model, gpu_type, *ttft, curve::read_dir(dir)?);
            println!("{}", serde_json::to_string_pretty(&c)?);
            return Ok(0);
        }
        Source::Apply {
            advice,
            act,
            batch_quota,
            target,
        } => {
            let advice = read_json(advice, "an advice file")?;
            return Ok(code(
                run_apply(&advice, act, batch_quota, target, journal).await?,
                2,
            ));
        }
        Source::Set { changes, act } => return Ok(code(run_set(changes, act, journal).await?, 2)),
        Source::Tune {
            target,
            values,
            matcher,
            act,
        } => {
            return Ok(code(
                run_tune(target, values, matcher, act, journal).await?,
                2,
            ));
        }
        Source::Run {
            hours,
            interval,
            once,
            react,
            react_max,
            wake_on,
            max_changes,
            batch_quota,
            target,
            act,
        } => {
            let ok = run_loop(
                cli,
                *hours,
                *interval,
                *once,
                (*react, *react_max, wake_on),
                *max_changes,
                batch_quota,
                target,
                act,
            )
            .await?;
            return Ok(code(ok, 2));
        }
        Source::Investigate {
            question,
            hours,
            turns,
            act,
        } => {
            let cluster = k8s::Deployments::new(&act.namespace).await?;
            let curves = cli
                .curves
                .as_deref()
                .map(curve::load_dir)
                .transpose()?
                .unwrap_or_default();
            let samples = drop_windows(
                prom::samples(std::slice::from_ref(&act.prom), *hours, &act.ttft).await?,
                &cli.exclude_window,
            );
            let evidence = agent::Evidence {
                samples: &samples,
                curves: &curves,
                light: cli.light,
                forecast: forecast(cli),
            };
            // No ranges and no changes allowed: the gate refuses every write.
            let gate = agent::Gate {
                ranges: Vec::new(),
                max_changes: 0,
                ordered: false,
            };
            let mut tested = Vec::new();
            let mut hands = ClusterHands {
                cluster: &cluster,
                act,
                batch_quota: &[],
                targets: &[],
                journal: cli.journal.as_deref(),
                approve: false,
                measure_cmd: None,
                measure_job: None,
                curves_configmap: None,
                curves: None,
                tested: &mut tested,
            };
            let goal = format!(
                "Investigate only. You may not change anything and every change would be refused. Question: {}\n\nStart with get_history, then get_workload_status for each Deployment involved, get_latency and the fleet report. In your report give the cause with the evidence for it, say what you could not establish, and propose exactly one next step for the engineer.",
                question.as_deref().unwrap_or(
                    "why was the most recent change rolled back or why did it fail, and what should be done?"
                )
            );
            let limits = agent::Limits {
                max_turns: *turns,
                max_total_tokens: cli.agent_max_tokens,
            };
            let op = agent::operate(
                &claude()?,
                &evidence,
                &goal,
                &gate,
                &mut hands,
                limits,
                show_entry,
            )
            .await?;
            let out = serde_json::json!({ "investigation": &op.finish, "turns": op.turns, "tokens_used": op.tokens_used });
            if let Some(path) = cli.journal.as_deref() {
                journal::append(path, &out).await?;
            }
            println!("{}", serde_json::to_string_pretty(&out)?);
            return Ok(code(op.finish.is_some(), 3));
        }
        Source::OperateFleet {
            goal,
            cluster,
            namespace,
            hours,
            prices,
            gateway,
            every,
            max_changes,
            turns,
            ttft,
            min_share,
            settle,
            approve,
        } => {
            let mut sites = Vec::new();
            for spec in cluster {
                let (name, rest) = spec
                    .split_once('=')
                    .context("--cluster is NAME=KUBECONFIG,URL")?;
                let (config, url) = rest
                    .split_once(',')
                    .context("--cluster is NAME=KUBECONFIG,URL")?;
                sites.push(Site {
                    name: name.to_owned(),
                    cluster: k8s::Deployments::from_kubeconfig(config.as_ref(), namespace).await?,
                    prom: url.to_owned(),
                });
            }
            let gateway = gateway
                .as_deref()
                .map(|g| {
                    let (at, rest) = g.split_once(':')?;
                    let (name, model) = rest.split_once('=')?;
                    Some((at, name, model))
                })
                .map(|g| g.context("--gateway is CLUSTER:GATEWAY=MODEL"))
                .transpose()?;
            let urls: Vec<String> = sites
                .iter()
                .map(|s| format!("{}={}", s.name, s.prom))
                .collect();
            let gate = agent::Gate {
                ranges: Vec::new(),
                max_changes: *max_changes,
                ordered: true,
            };
            let limits = agent::Limits {
                max_turns: *turns,
                max_total_tokens: cli.agent_max_tokens,
            };
            let goal = format!(
                "{goal}\n\nThis fleet spans clusters: {}. Targets are CLUSTER:TARGET. plan_changes returns the placement as steps in rollout order (grow where traffic is going, move the gateway weights, then shrink behind); apply them in that order.",
                sites
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let client = claude()?;
            let mut approve = *approve;
            loop {
                let _cycle = trace::span("tokengrid.cycle", []);
                let cycle = async {
                    let samples = drop_windows(
                        prom::samples(&urls, *hours, ttft).await?,
                        &cli.exclude_window,
                    );
                    let curves = cli
                        .curves
                        .as_deref()
                        .map(curve::load_dir)
                        .transpose()?
                        .unwrap_or_default();
                    let evidence = agent::Evidence {
                        samples: &samples,
                        curves: &curves,
                        light: cli.light,
                        forecast: forecast(cli),
                    };
                    let mut hands = FleetHands {
                        sites: &sites,
                        cli,
                        hours: *hours,
                        ttft,
                        min_share: *min_share,
                        settle: *settle,
                        prices: prices.as_deref(),
                        gateway,
                        approve,
                    };
                    let op = agent::operate(
                        &client, &evidence, &goal, &gate, &mut hands, limits, show_entry,
                    )
                    .await?;
                    let out = serde_json::json!({ "operate": &op, "dry_run": !approve });
                    // Printed first, so the record exists somewhere if the journal is away.
                    println!("{}", serde_json::to_string_pretty(&out)?);
                    if let Some(path) = cli.journal.as_deref() {
                        journal::append(path, &out)
                            .await
                            .context(journal::Unrecorded)?;
                    }
                    let rolled_back = op.changes.iter().any(|c| c.applied.stops_changes());
                    anyhow::Ok((rolled_back, op.finish.is_some()))
                };
                let Some(every) = every else {
                    let (rolled_back, finished) = cycle.await?;
                    return Ok(if rolled_back { 2 } else { code(finished, 3) });
                };
                match cycle.await {
                    Ok((true, _)) if approve => {
                        eprintln!("a change was rolled back or failed: dry runs only from here on");
                        approve = false;
                    }
                    Ok(_) => {}
                    Err(e) if e.downcast_ref::<journal::Unrecorded>().is_some() => {
                        eprintln!("{e:#}: dry runs only from here on");
                        approve = false;
                    }
                    // One cluster's metrics being away must not end the controller.
                    Err(e) => eprintln!("cycle skipped: {e:#}"),
                }
                tokio::time::sleep(std::time::Duration::from_secs(*every)).await;
            }
        }
        Source::Place {
            url,
            hours,
            ttft,
            prices,
            out,
        } => {
            let samples =
                drop_windows(prom::samples(url, *hours, ttft).await?, &cli.exclude_window);
            run_place(&samples, cli, prices.as_deref(), out.as_deref())?;
            return Ok(0);
        }
        Source::Operate {
            goal,
            hours,
            max_changes,
            turns,
            every,
            allow,
            batch_quota,
            target,
            measure_cmd,
            measure_job,
            curves_configmap,
            act,
        } => {
            let mut tested = cli.exclude_window.clone();
            let gate = agent::Gate {
                ranges: allow.iter().map(|a| range(a)).collect::<Result<_>>()?,
                max_changes: *max_changes,
                ordered: false,
            };
            let cluster = k8s::Deployments::new(&act.namespace).await?;
            let client = claude()?;
            let limits = agent::Limits {
                max_turns: *turns,
                max_total_tokens: cli.agent_max_tokens,
            };
            let mut approve = act.approve;
            loop {
                let _cycle = trace::span("tokengrid.cycle", []);
                // Read each cycle: the agent's own measurements land here.
                let curves = cli
                    .curves
                    .as_deref()
                    .map(curve::load_dir)
                    .transpose()?
                    .unwrap_or_default();
                let samples = drop_windows(
                    prom::samples(std::slice::from_ref(&act.prom), *hours, &act.ttft).await?,
                    &tested,
                );
                let evidence = agent::Evidence {
                    samples: &samples,
                    curves: &curves,
                    light: cli.light,
                    forecast: forecast(cli),
                };
                let mut hands = ClusterHands {
                    cluster: &cluster,
                    act,
                    batch_quota,
                    targets: target,
                    journal: cli.journal.as_deref(),
                    approve,
                    measure_cmd: measure_cmd.as_deref(),
                    measure_job: measure_job.as_deref(),
                    curves: cli.curves.as_deref(),
                    curves_configmap: curves_configmap.as_deref(),
                    tested: &mut tested,
                };
                let op = agent::operate(
                    &client, &evidence, goal, &gate, &mut hands, limits, show_entry,
                )
                .await?;
                let out = serde_json::json!({ "operate": &op, "dry_run": !approve });
                if let Some(path) = cli.journal.as_deref() {
                    journal::append(path, &out).await?;
                }
                println!("{}", serde_json::to_string_pretty(&out)?);
                let rolled_back = op.changes.iter().any(|c| c.applied.stops_changes());
                let Some(every) = every else {
                    return Ok(if rolled_back {
                        2
                    } else {
                        code(op.finish.is_some(), 3)
                    });
                };
                if rolled_back && approve {
                    // A rollback means its judgment was wrong here; a human should look.
                    eprintln!("a change was rolled back or failed: dry runs only from here on");
                    approve = false;
                }
                tokio::time::sleep(std::time::Duration::from_secs(*every)).await;
            }
        }
        Source::Ask {
            question,
            url,
            hours,
            ttft,
        } => {
            let samples =
                drop_windows(prom::samples(url, *hours, ttft).await?, &cli.exclude_window);
            let curves = cli
                .curves
                .as_deref()
                .map(curve::load_dir)
                .transpose()?
                .unwrap_or_default();
            let evidence = agent::Evidence {
                samples: &samples,
                curves: &curves,
                light: cli.light,
                forecast: forecast(cli),
            };
            let answer = agent::ask(&claude()?, &evidence, question, limits(cli)).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&answer)?);
            } else {
                println!("{}", answer.text);
                eprintln!(
                    "\n({} turns, {} tokens, stopped: {})",
                    answer.turns, answer.tokens_used, answer.stopped
                );
            }
            return Ok(code(!answer.text.is_empty(), 3));
        }
        Source::Start {
            url,
            namespace,
            ttft,
        } => {
            let ok = start(url.as_deref(), namespace.as_deref(), ttft.as_deref(), cli).await?;
            return Ok(code(ok, 1));
        }
        Source::Route {
            routes,
            demand_tpm,
            max_error_rate,
            gateway,
            namespace,
            prom,
            ttft,
            min_share,
            settle,
            approve,
        } => {
            let act = namespace
                .clone()
                .zip(prom.clone())
                .map(|(namespace, prom)| Act {
                    namespace,
                    prom,
                    ttft: ttft.clone(),
                    min_share: *min_share,
                    settle: *settle,
                    approve: *approve,
                });
            let ok = run_route(
                routes,
                *demand_tpm,
                cli.headroom,
                *max_error_rate,
                gateway.as_deref().zip(act.as_ref()),
                journal,
            )
            .await?;
            return Ok(code(ok, 2));
        }
        Source::Journal { path } => {
            println!("{} entries, chain intact", journal::verify(path).await?);
            return Ok(0);
        }
        Source::Onboard { namespace, out } => {
            let found = k8s::Deployments::new(namespace)
                .await?
                .model_servers()
                .await?;
            ensure!(
                !found.is_empty(),
                "no Deployment in {namespace} looks like a model server (a vLLM image or a --model argument)"
            );
            std::fs::create_dir_all(out)?;
            for m in &found {
                let path = out.join(format!("{}-podmonitor.yaml", m.name));
                std::fs::write(&path, podmonitor(namespace, m))?;
                println!("wrote {}", path.display());
            }
            println!(
                "\nReview, then: kubectl -n {namespace} apply -f {}\nNeeds the Prometheus Operator. Without it, scrape each pod's /metrics; see deploy/monitoring/README.md.",
                out.display()
            );
            return Ok(0);
        }
        Source::Providers {
            url,
            minutes,
            billed,
            hours,
            routes,
        } => {
            let out = if *billed {
                // Keys first: without one, nothing is requested.
                let readers = billing::readers(|name| std::env::var(name).ok())?;
                let prices: Vec<gateway::Route> = routes
                    .as_deref()
                    .map(|p| read_json(p, "a routes file"))
                    .transpose()?
                    .unwrap_or_default();
                let report = billing::report(url, &readers, &prices, hours.unwrap_or(24)).await?;
                serde_json::to_string_pretty(&report)?
            } else {
                serde_json::to_string_pretty(&prom::providers(url, *minutes).await?)?
            };
            println!("{out}");
            return Ok(0);
        }
        Source::Doctor {
            url,
            ttft,
            namespace,
        } => {
            let ok = doctor(url, ttft, namespace.as_deref()).await;
            println!(
                "\n{}",
                if ok {
                    "Ready. Run `tokengrid start` for the commands that fit this cluster."
                } else {
                    "Fix the FAIL lines, then run doctor again."
                }
            );
            return Ok(code(ok, 1));
        }
        Source::Prom { url, hours, ttft } => prom::samples(url, *hours, ttft).await?,
        Source::Mcp { url, ttft, curves } => {
            // With no --url, find the Prometheus as `start` does. Nothing may be printed
            // here: standard output is the protocol.
            let mut kept = None;
            let urls = if url.is_empty() {
                let found = k8s::discover().await?;
                let (ns, service, port) = found
                    .prometheus
                    .first()
                    .context("no Prometheus service found in the cluster; pass --url")?;
                let (local, forward) = forward(ns, service, *port)?;
                kept = Some(forward);
                vec![local]
            } else {
                url.clone()
            };
            let server = mcp::Fleet {
                urls,
                ttft: ttft.clone(),
                curves: curves.clone().or_else(|| cli.curves.clone()),
                journal: journal.map(std::path::Path::to_path_buf),
            };
            mcp::serve(server).await?;
            drop(kept);
            return Ok(0);
        }
        Source::Csv { path } => csv::Reader::from_path(path)
            .with_context(|| format!("cannot open {}", path.display()))?
            .deserialize()
            .collect::<Result<_, _>>()
            .context("bad CSV row")?,
        Source::Demo => {
            println!("SYNTHETIC fleet. Shows the report, not a result.\n");
            demo()
        }
    };
    let samples = drop_windows(samples, &cli.exclude_window);
    if let Some(path) = &cli.replay {
        let r = replay::replay(
            &samples,
            &read_json::<advise::Advice>(path, "an advice file")?,
        );
        println!("{}", serde_json::to_string_pretty(&r)?);
        return Ok(code(r.regressions == 0, 4));
    }
    if let Some(path) = &cli.buy {
        let curves = cli
            .curves
            .as_deref()
            .map(curve::load_dir)
            .transpose()?
            .unwrap_or_default();
        let b = buy::buy(&samples, &curves, &read_json(path, "a prices file")?);
        println!("{}", serde_json::to_string_pretty(&b)?);
        return Ok(0);
    }
    if let Some(dir) = &cli.advise {
        let curves = curve::load_dir(dir)?;
        if let Some(f) = forecast(cli).filter(|_| cli.backtest) {
            // The old policy beside it: a fixed season (a day unless given) and headroom.
            let fixed = Forecast {
                season_secs: f.season_secs.or(Some(86_400)),
                quantile: 0.0,
                ..f
            };
            let (r, old) = replay::compare(&samples, &curves, cli.headroom, f, fixed);
            let mut out = serde_json::to_value(&r)?;
            out["fixed"] = serde_json::to_value(&old)?;
            println!("{}", serde_json::to_string_pretty(&out)?);
            return Ok(code(r.regressions == 0, 4));
        }
        if cli.agent {
            let client = claude()?;
            let evidence = agent::Evidence {
                samples: &samples,
                curves: &curves,
                light: cli.light,
                forecast: forecast(cli),
            };
            let limits = limits(cli);
            let outcome = agent::run(&client, &evidence, limits).await?;
            if let Some(path) = journal {
                journal::append(path, &serde_json::json!({ "agent": &outcome })).await?;
            }
            println!("{}", serde_json::to_string_pretty(&outcome)?);
            return Ok(code(outcome.proposal.is_some(), 3));
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&advise::advise_with(
                &samples,
                &curves,
                cli.headroom,
                forecast(cli)
            ))?
        );
        return Ok(0);
    }
    let report = analyse(&samples, cli.light);
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        show(&report);
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fast_path_stops_at_its_ceiling_and_resumes_after_a_scale_down() {
        let mut base = std::collections::BTreeMap::new();
        // Found at 1: may go to 2, then 3, then no further.
        assert!(may_react(&mut base, "hot", 1, 2));
        assert!(may_react(&mut base, "hot", 2, 2));
        assert!(!may_react(&mut base, "hot", 3, 2));
        // Another target has its own count.
        assert!(may_react(&mut base, "mid", 3, 2));
        // The regular cycle scaled it back: reacting is allowed again.
        assert!(may_react(&mut base, "hot", 2, 2));
        assert!(!may_react(&mut base, "hot", 1, 0));
    }

    #[test]
    fn a_podmonitor_selects_the_model_server_by_its_labels_and_port() {
        let mut m = k8s::ModelServer {
            name: "hot".into(),
            labels: [("app".to_owned(), "hot".to_owned())].into(),
            port_name: Some("http".into()),
            port: 8000,
        };
        let named = podmonitor("lab", &m);
        assert!(named.contains("kind: PodMonitor") && named.contains("namespace: lab"));
        assert!(named.contains(r#"matchLabels: { app: "hot" }"#) && named.contains("- port: http"));
        m.port_name = None;
        assert!(podmonitor("lab", &m).contains("- portNumber: 8000"));
    }
}
