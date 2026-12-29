use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use observe::{Bucket, Report, Sample, analyse, curve, demo, prom};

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
    let samples: Vec<Sample> = match &cli.source {
        Source::Prom { url, hours, ttft } => {
            prom::samples_from(&prom::fetch(url, *hours, ttft).await?)
        }
        Source::Csv { path } => csv::Reader::from_path(path)
            .with_context(|| format!("cannot open {}", path.display()))?
            .deserialize()
            .collect::<Result<_, _>>()
            .context("bad CSV row")?,
        Source::Curve { .. } => unreachable!("handled above"),
        Source::Demo => {
            println!("SYNTHETIC fleet. Shows the report, not a result.\n");
            demo()
        }
    };
    let report = analyse(&samples, cli.light);
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        show(&report);
    }
    Ok(())
}
