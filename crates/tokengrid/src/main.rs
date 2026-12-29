use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tokengrid::apply::Adapter as _;
use tokengrid::apply::{Step, Verifier};
use tokengrid::{
    Bucket, Report, Sample, advise, agent, analyse, apply, buy, curve, demo, drop_windows, gateway,
    journal, k8s, mcp, prom, replay,
};

/// Read-only audit of where reserved GPU-hours go and what they produce.
#[derive(Parser)]
#[command(version, about)]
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
    /// With `--advise`: let the capacity agent read the evidence, choose the headroom
    /// and say what to measure next. Calls the Claude API; proposes only, never applies.
    #[arg(long, global = true, requires = "advise")]
    agent: bool,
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
    /// Append what was proposed and done to this hash-chained file.
    #[arg(long, global = true)]
    journal: Option<PathBuf>,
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
    /// Query a Prometheus that scrapes the NVIDIA DCGM exporter and vLLM. Set `PROM_TOKEN` for bearer auth.
    Prom {
        /// Repeat for several clusters. `name=URL` labels a cluster; GPUs and pods
        /// are then reported as `name/...`.
        #[arg(long, required = true)]
        url: Vec<String>,
        #[arg(long, default_value_t = 24.0)]
        hours: f64,
        /// First-token target in seconds; must be a vLLM histogram bucket bound.
        #[arg(long, default_value = "1.0")]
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
        /// The only namespace this run may touch.
        #[arg(long)]
        namespace: String,
        /// Prometheus used to verify the fleet after each change.
        #[arg(long)]
        prom: String,
        /// First-token target in seconds; must be a vLLM histogram bucket bound.
        #[arg(long, default_value = "1.0")]
        ttft: String,
        /// Share of requests that must meet the target after each change.
        #[arg(long, default_value_t = 0.95)]
        min_share: f64,
        /// Seconds to wait after each change before verifying.
        #[arg(long, default_value_t = 120)]
        settle: u64,
        /// Apply the plan. Without this the run is a dry run.
        #[arg(long)]
        approve: bool,
        /// Give GPUs the plan leaves free to batch work: `<clusterqueue>/<flavor>=<gpu type>`
        /// sets that Kueue quota to the GPUs of that type not held by model servers. Repeatable.
        #[arg(long)]
        batch_quota: Vec<String>,
    },
    /// Stage 4: split one model's traffic across routes (own GPUs, providers) from a
    /// routes file, cheapest first within limits. With `--gateway`, apply the weights
    /// to a `LiteLLM` gateway; a dry run unless `--approve` is given.
    Route {
        /// JSON array of `{name, price_per_mtok, tokens_per_min_limit, error_rate}`.
        routes: PathBuf,
        /// Tokens per minute to place.
        #[arg(long)]
        demand_tpm: f64,
        /// A route failing more often than this gets no traffic.
        #[arg(long, default_value_t = 0.05)]
        max_error_rate: f64,
        /// `ConfigMap` and Deployment name of the gateway to change.
        #[arg(long, requires = "namespace", requires = "prom")]
        gateway: Option<String>,
        #[arg(long)]
        namespace: Option<String>,
        #[arg(long)]
        prom: Option<String>,
        #[arg(long, default_value = "1.0")]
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
    /// Serve the fleet report and replica advice to any agent over the Model Context
    /// Protocol, on standard input and output. Read-only.
    Mcp {
        /// As for `prom`: repeatable, `name=URL` for several clusters.
        #[arg(long, required = true)]
        url: Vec<String>,
        #[arg(long, default_value = "1.0")]
        ttft: String,
        /// Capacity curves for replica advice.
        #[arg(long)]
        curves: Option<PathBuf>,
    },
    /// First run: check that everything Tokengrid needs is reachable and say what to do next.
    Doctor {
        #[arg(long)]
        url: String,
        #[arg(long, default_value = "1.0")]
        ttft: String,
        /// Also check access to Deployments in this namespace.
        #[arg(long)]
        namespace: Option<String>,
    },
}

struct PromHealth<'a> {
    url: &'a str,
    le: &'a str,
    window: u64,
    min_share: f64,
}
impl Verifier for PromHealth<'_> {
    async fn healthy(&self) -> Result<bool> {
        // No requests in the window means nothing was harmed.
        Ok(prom::slo_share(self.url, self.le, self.window)
            .await?
            .is_none_or(|s| s >= self.min_share))
    }
}

/// Print the plan, or apply it when approved. Records both in the journal.
#[allow(clippy::too_many_arguments)]
async fn execute(
    steps: Vec<Step>,
    stale: &[String],
    cluster: &k8s::Deployments,
    namespace: &str,
    health: &PromHealth<'_>,
    settle: u64,
    approve: bool,
    journal: Option<&std::path::Path>,
) -> Result<bool> {
    let steps = apply::ordered(steps);
    let (out, ok) = if approve {
        let (log, ok) = apply::run(
            &steps,
            cluster,
            health,
            std::time::Duration::from_secs(settle),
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
    if let Some(path) = journal {
        journal::append(path, &out)?;
    }
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(ok)
}

#[allow(clippy::too_many_arguments)]
async fn run_apply(
    advice: &std::path::Path,
    namespace: &str,
    health: &PromHealth<'_>,
    settle: u64,
    approve: bool,
    batch_quota: &[String],
    journal: Option<&std::path::Path>,
) -> Result<bool> {
    let body = std::fs::read_to_string(advice)
        .with_context(|| format!("cannot read {}", advice.display()))?;
    let advice: advise::Advice = serde_json::from_str(&body).context("not an advice file")?;
    let cluster = k8s::Deployments::new(namespace).await?;
    let mut steps = Vec::new();
    let mut stale = Vec::new();
    for c in &advice.changes {
        let Some(to) = c.proposed else { continue };
        let mut target = None;
        for pod in &c.pods {
            target = cluster.owner_of(pod).await?;
            if target.is_some() {
                break;
            }
        }
        // Every pod the plan named is gone: the plan is stale for this model.
        let Some(target) = target else {
            stale.push(c.model.clone());
            continue;
        };
        steps.push(Step {
            target,
            model: c.model.clone(),
            from: i32::try_from(c.current)?,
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
                steps
                    .iter()
                    .find(|s| s.model == c.model)
                    .map_or(c.current, |s| usize::try_from(s.to).unwrap_or(c.current))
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
    execute(
        steps, &stale, &cluster, namespace, health, settle, approve, journal,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_route(
    routes: &std::path::Path,
    demand_tpm: f64,
    headroom: f64,
    max_error_rate: f64,
    gateway: Option<&str>,
    namespace: Option<&str>,
    health: Option<&PromHealth<'_>>,
    settle: u64,
    approve: bool,
    journal: Option<&std::path::Path>,
) -> Result<bool> {
    let body = std::fs::read_to_string(routes)
        .with_context(|| format!("cannot read {}", routes.display()))?;
    let routes: Vec<gateway::Route> = serde_json::from_str(&body).context("not a routes file")?;
    let split = gateway::split(demand_tpm, &routes, headroom, max_error_rate);
    let (Some(gateway), Some(namespace), Some(health)) = (gateway, namespace, health) else {
        println!("{}", serde_json::to_string_pretty(&split)?);
        return Ok(true);
    };
    if split.shares.iter().all(|s| s.weight == 0) {
        anyhow::bail!("no usable route: refusing to set every weight to zero");
    }
    let cluster = k8s::Deployments::new(namespace).await?;
    let mut steps = Vec::new();
    for share in &split.shares {
        let target = format!("gateway/{gateway}/{}", share.name);
        steps.push(Step {
            from: cluster.get(&target).await?,
            to: i32::try_from(share.weight)?,
            model: share.name.clone(),
            target,
        });
    }
    execute(
        steps,
        &[],
        &cluster,
        namespace,
        health,
        settle,
        approve,
        journal,
    )
    .await
}

/// One line per check; returns whether every required check passed.
async fn doctor(url: &str, ttft: &str, namespace: Option<&str>) -> bool {
    let count = async |query: String| {
        prom::instant(url, &query)
            .await
            .map(|v| v.first().copied().unwrap_or(0.0))
    };
    let mut ok = true;
    let mut line = |required: bool, name: &str, result: Result<bool>, fix: &str| {
        let (mark, detail) = match &result {
            Ok(true) => ("ok  ", String::new()),
            Ok(false) => (
                if required { "FAIL" } else { "skip" },
                format!("  -> {fix}"),
            ),
            Err(e) => (
                if required { "FAIL" } else { "skip" },
                format!("  -> {e:#}. {fix}"),
            ),
        };
        ok &= !required || matches!(result, Ok(true));
        println!("[{mark}] {name}{detail}");
    };
    line(
        true,
        "Prometheus answers",
        count("vector(1)".into()).await.map(|v| v > 0.0),
        "check --url, and set PROM_TOKEN if it needs a bearer token",
    );
    line(
        true,
        "GPU metrics (NVIDIA DCGM exporter)",
        count("count(DCGM_FI_DEV_GPU_UTIL)".into())
            .await
            .map(|v| v > 0.0),
        "have Prometheus scrape the DCGM exporter",
    );
    line(
        true,
        "model server metrics (vLLM)",
        count("count(vllm:num_requests_running)".into())
            .await
            .map(|v| v > 0.0),
        "have Prometheus scrape each vLLM pod's /metrics",
    );
    line(
        true,
        &format!("first-token histogram has a {ttft}s bucket"),
        count(format!(
            "count(vllm:time_to_first_token_seconds_bucket{{le=\"{ttft}\"}})"
        ))
        .await
        .map(|v| v > 0.0),
        "pick a --ttft that is one of vLLM's histogram bounds, such as 0.5 or 1.0",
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
    println!();
    if ok {
        println!(
            "Ready. Next:\n  tokengrid prom --url {url} --hours 24          where the GPU-hours went\n  tokengrid curve <sweep dir> --model M --gpu-type T   measure capacity (see lab/sweep.sh)\n  tokengrid --advise <curves dir> prom --url {url}   proposed replica counts"
        );
    } else {
        println!("Fix the FAIL lines, then run doctor again.");
    }
    ok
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

#[tokio::main(flavor = "current_thread")]
#[allow(clippy::too_many_lines)]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let journal = cli.journal.as_deref();
    let samples: Vec<Sample> = match &cli.source {
        Source::Curve {
            dir,
            model,
            gpu_type,
            ttft,
        } => {
            let c = curve::fit(model, gpu_type, *ttft, curve::read_dir(dir)?);
            println!("{}", serde_json::to_string_pretty(&c)?);
            return Ok(());
        }
        Source::Apply {
            advice,
            namespace,
            prom,
            ttft,
            min_share,
            settle,
            approve,
            batch_quota,
        } => {
            let health = PromHealth {
                url: prom,
                le: ttft,
                window: (*settle).max(60),
                min_share: *min_share,
            };
            if !run_apply(
                advice,
                namespace,
                &health,
                *settle,
                *approve,
                batch_quota,
                journal,
            )
            .await?
            {
                std::process::exit(2);
            }
            return Ok(());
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
            let health = prom.as_deref().map(|url| PromHealth {
                url,
                le: ttft,
                window: (*settle).max(60),
                min_share: *min_share,
            });
            let ok = run_route(
                routes,
                *demand_tpm,
                cli.headroom,
                *max_error_rate,
                gateway.as_deref(),
                namespace.as_deref(),
                health.as_ref(),
                *settle,
                *approve,
                journal,
            )
            .await?;
            if !ok {
                std::process::exit(2);
            }
            return Ok(());
        }
        Source::Journal { path } => {
            println!("{} entries, chain intact", journal::verify(path)?);
            return Ok(());
        }
        Source::Doctor {
            url,
            ttft,
            namespace,
        } => {
            if !doctor(url, ttft, namespace.as_deref()).await {
                std::process::exit(1);
            }
            return Ok(());
        }
        Source::Prom { url, hours, ttft } => prom::samples(url, *hours, ttft).await?,
        Source::Mcp { url, ttft, curves } => {
            let server = mcp::Fleet {
                urls: url.clone(),
                ttft: ttft.clone(),
                curves: curves.clone(),
            };
            return mcp::serve(server).await;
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
        if r.regressions > 0 {
            std::process::exit(4);
        }
        return Ok(());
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
        return Ok(());
    }
    if let Some(dir) = &cli.advise {
        let curves = curve::load_dir(dir)?;
        if cli.agent {
            let client = anthropic::Client::from_env().context(
                "no Claude API credentials: run `ant auth login` or set ANTHROPIC_API_KEY",
            )?;
            let evidence = agent::Evidence {
                samples: &samples,
                curves: &curves,
                light: cli.light,
            };
            let limits = agent::Limits {
                max_turns: cli.agent_max_turns,
                max_total_tokens: cli.agent_max_tokens,
            };
            let outcome = agent::run(&client, &evidence, limits).await?;
            if let Some(path) = journal {
                journal::append(path, &serde_json::json!({ "agent": &outcome }))?;
            }
            println!("{}", serde_json::to_string_pretty(&outcome)?);
            if outcome.proposal.is_none() {
                std::process::exit(3);
            }
            return Ok(());
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&advise::advise(&samples, &curves, cli.headroom))?
        );
        return Ok(());
    }
    let report = analyse(&samples, cli.light);
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        show(&report);
    }
    Ok(())
}
