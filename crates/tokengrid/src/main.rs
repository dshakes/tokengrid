use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tokengrid::apply::{Step, Verifier};
use tokengrid::{Bucket, Report, Sample, advise, agent, analyse, apply, curve, demo, k8s, prom};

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
}

#[derive(Subcommand)]
enum Source {
    /// Query a Prometheus that scrapes the NVIDIA DCGM exporter and vLLM. Set `PROM_TOKEN` for bearer auth.
    Prom {
        #[arg(long)]
        url: String,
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

async fn run_apply(
    advice: &std::path::Path,
    namespace: &str,
    health: &PromHealth<'_>,
    settle: u64,
    approve: bool,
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
    let steps = apply::ordered(steps);
    if !approve {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &serde_json::json!({ "dry_run": true, "namespace": namespace, "steps": steps, "stale": stale })
            )?
        );
        return Ok(true);
    }
    let (log, ok) = apply::run(
        &steps,
        &cluster,
        health,
        std::time::Duration::from_secs(settle),
    )
    .await?;
    println!(
        "{}",
        serde_json::to_string_pretty(
            &serde_json::json!({ "ok": ok, "events": log, "stale": stale })
        )?
    );
    Ok(ok)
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

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Source::Curve {
        dir,
        model,
        gpu_type,
        ttft,
    } = &cli.source
    {
        let c = curve::fit(model, gpu_type, *ttft, curve::read_dir(dir)?);
        println!("{}", serde_json::to_string_pretty(&c)?);
        return Ok(());
    }
    if let Source::Apply {
        advice,
        namespace,
        prom,
        ttft,
        min_share,
        settle,
        approve,
    } = &cli.source
    {
        let health = PromHealth {
            url: prom,
            le: ttft,
            window: (*settle).max(60),
            min_share: *min_share,
        };
        if !run_apply(advice, namespace, &health, *settle, *approve).await? {
            std::process::exit(2);
        }
        return Ok(());
    }
    let samples: Vec<Sample> = match &cli.source {
        Source::Prom { url, hours, ttft } => {
            prom::samples_from(&prom::fetch(url, *hours, ttft).await?)
        }
        Source::Csv { path } => csv::Reader::from_path(path)
            .with_context(|| format!("cannot open {}", path.display()))?
            .deserialize()
            .collect::<Result<_, _>>()
            .context("bad CSV row")?,
        Source::Curve { .. } | Source::Apply { .. } => unreachable!("handled above"),
        Source::Demo => {
            println!("SYNTHETIC fleet. Shows the report, not a result.\n");
            demo()
        }
    };
    if let Some(dir) = &cli.advise {
        let mut curves = Vec::new();
        for entry in
            std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))?
        {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "json") {
                let body = std::fs::read_to_string(&path)?;
                curves.push(
                    serde_json::from_str(&body)
                        .with_context(|| format!("{} is not a curve", path.display()))?,
                );
            }
        }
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
