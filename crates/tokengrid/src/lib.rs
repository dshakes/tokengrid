//! Stage 0 observer: where reserved GPU-hours go, and what they produce.
//!
//! Every GPU-step lands in exactly one [`Bucket`]. The headline is tokens that
//! met the first-token target, per reserved GPU-hour.
//!
//! ponytail: one cluster, a pod's tokens are split evenly over its GPUs, and a
//! replica's "busy level" is its own 95th percentile, so a replica that is never
//! busy looks fine. Stage 1 replaces that with measured capacity curves.
#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod advise;
pub mod agent;
pub mod apply;
pub mod billing;
pub mod buy;
pub mod curve;
pub mod forecast;
pub mod gateway;
pub mod journal;
pub mod k8s;
pub mod mcp;
pub mod place;
pub mod prom;
pub mod replay;
pub mod trace;

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

/// Seconds per observation step.
pub const STEP_SECS: i64 = 300;

/// One GPU during one step.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Sample {
    /// Step start, Unix seconds.
    pub ts: i64,
    pub gpu: String,
    pub gpu_type: String,
    /// Empty when no model server holds the GPU.
    #[serde(default)]
    pub pod: String,
    #[serde(default)]
    pub model: String,
    /// Tokens generated on this GPU in the step.
    pub tokens: f64,
    /// Share of requests within the first-token target; `None` when unknown.
    #[serde(default)]
    pub ttft_ok: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Bucket {
    /// No pod holds the GPU.
    Unallocated,
    /// A pod holds it and that model served nothing in the step.
    ColdModel,
    /// The model served traffic; this replica served none.
    SpareReplica,
    /// The replica served under the `light` share of its own busy level.
    LightLoad,
    Working,
}

impl Bucket {
    pub const ALL: [Bucket; 5] = [
        Bucket::Unallocated,
        Bucket::ColdModel,
        Bucket::SpareReplica,
        Bucket::LightLoad,
        Bucket::Working,
    ];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Bucket::Unallocated => "unallocated",
            Bucket::ColdModel => "cold model",
            Bucket::SpareReplica => "spare replica",
            Bucket::LightLoad => "light load",
            Bucket::Working => "working",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub gpu_hours: f64,
    pub hours: BTreeMap<Bucket, f64>,
    pub tokens: f64,
    pub slo_tokens: f64,
    pub slo_tokens_per_gpu_hour: f64,
    /// Tokens within target per GPU-hour, by GPU type.
    pub by_gpu_type: BTreeMap<String, f64>,
    /// Per cluster, when the samples come from more than one:
    /// (GPU-hours, share of them working, tokens within target per GPU-hour).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub by_cluster: BTreeMap<String, (f64, f64, f64)>,
    /// Models holding GPUs while serving nothing: (model, GPU-hours), largest first.
    pub cold_models: Vec<(String, f64)>,
    /// Rows with traffic and no latency data; counted as within target.
    pub ttft_unknown_rows: usize,
}

/// Drop every sample inside any `(start, end)` window, Unix seconds inclusive.
/// Used to keep load-test traffic out of the demand a plan is sized on.
#[must_use]
pub fn drop_windows(samples: Vec<Sample>, windows: &[(i64, i64)]) -> Vec<Sample> {
    samples
        .into_iter()
        // A step covers the STEP_SECS before its timestamp.
        .filter(|s| {
            !windows
                .iter()
                .any(|(a, b)| s.ts > *a && s.ts - STEP_SECS < *b)
        })
        .collect()
}

/// Nearest-rank 95th percentile. Empty input gives 0.
fn p95(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(f64::total_cmp);
    let rank = (values.len() * 95).div_ceil(100).max(1);
    values[rank - 1]
}

/// Classify every sample and total the result. `light` is the share of a
/// replica's busy level below which it counts as lightly loaded.
#[must_use]
pub fn analyse(samples: &[Sample], light: f64) -> Report {
    let step_hours = STEP_SECS as f64 / 3600.0;
    let mut model_step: HashMap<(&str, i64), f64> = HashMap::new();
    let mut pod_tokens: HashMap<&str, Vec<f64>> = HashMap::new();
    for s in samples.iter().filter(|s| !s.pod.is_empty()) {
        *model_step.entry((&s.model, s.ts)).or_default() += s.tokens;
        pod_tokens.entry(&s.pod).or_default().push(s.tokens);
    }
    let busy: HashMap<&str, f64> = pod_tokens.iter_mut().map(|(p, v)| (*p, p95(v))).collect();

    let mut hours: BTreeMap<Bucket, f64> = Bucket::ALL.iter().map(|b| (*b, 0.0)).collect();
    let mut by_type: BTreeMap<&str, (f64, f64)> = BTreeMap::new();
    let mut by_cluster: BTreeMap<&str, (f64, f64, f64)> = BTreeMap::new();
    let mut cold: HashMap<&str, f64> = HashMap::new();
    let (mut tokens, mut slo_tokens, mut unknown) = (0.0, 0.0, 0usize);

    for s in samples {
        let bucket = if s.pod.is_empty() {
            Bucket::Unallocated
        } else if model_step
            .get(&(s.model.as_str(), s.ts))
            .copied()
            .unwrap_or(0.0)
            <= 0.0
        {
            *cold.entry(&s.model).or_default() += step_hours;
            Bucket::ColdModel
        } else if s.tokens <= 0.0 {
            Bucket::SpareReplica
        } else if s.tokens < light * busy.get(s.pod.as_str()).copied().unwrap_or(0.0) {
            Bucket::LightLoad
        } else {
            Bucket::Working
        };
        *hours.entry(bucket).or_default() += step_hours;
        if s.ttft_ok.is_none() && s.tokens > 0.0 {
            unknown += 1;
        }
        let good = s.tokens * s.ttft_ok.unwrap_or(1.0).clamp(0.0, 1.0);
        tokens += s.tokens;
        slo_tokens += good;
        let t = by_type.entry(&s.gpu_type).or_default();
        t.0 += step_hours;
        t.1 += good;
        // A GPU is `cluster/node/index` when several clusters were read.
        if s.gpu.matches('/').count() >= 2 {
            let cluster = s.gpu.split('/').next().unwrap_or_default();
            let c = by_cluster.entry(cluster).or_insert((0.0, 0.0, 0.0));
            c.0 += step_hours;
            c.1 += if bucket == Bucket::Working {
                step_hours
            } else {
                0.0
            };
            c.2 += good;
        }
    }

    let gpu_hours: f64 = hours.values().sum();
    let mut cold_models: Vec<(String, f64)> =
        cold.into_iter().map(|(m, h)| (m.to_owned(), h)).collect();
    cold_models.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    cold_models.truncate(10);
    Report {
        gpu_hours,
        hours,
        tokens,
        slo_tokens,
        slo_tokens_per_gpu_hour: if gpu_hours > 0.0 {
            slo_tokens / gpu_hours
        } else {
            0.0
        },
        by_gpu_type: by_type
            .into_iter()
            .map(|(k, (h, t))| (k.to_owned(), t / h))
            .collect(),
        by_cluster: by_cluster
            .into_iter()
            .map(|(k, (h, w, t))| (k.to_owned(), (h, w / h, t / h)))
            .collect(),
        cold_models,
        ttft_unknown_rows: unknown,
    }
}

/// One synthetic day on a ten-GPU fleet, for trying the report without a cluster.
#[must_use]
pub fn demo() -> Vec<Sample> {
    let fleet: [(&str, &str, &str); 10] = [
        ("hot", "hot-0", "A100"),
        ("hot", "hot-1", "A100"),
        ("hot", "hot-2", "A100"),
        ("hot", "hot-3", "A100"),
        ("mid", "mid-0", "L40S"),
        ("mid", "mid-1", "L40S"),
        ("tail-a", "tail-a-0", "L40S"),
        ("tail-b", "tail-b-0", "A100"),
        ("", "", "A100"),
        ("", "", "A100"),
    ];
    let mut out = Vec::with_capacity(288 * fleet.len());
    for step in 0..288_i64 {
        let hour = step as f64 / 12.0;
        let day = 0.15 + 0.85 * (1.0 - (hour - 14.0).abs() / 8.0).max(0.0);
        for (g, (model, pod, gpu_type)) in fleet.iter().enumerate() {
            let tokens = match *model {
                "hot" if *pod == "hot-3" && day < 0.5 => 0.0,
                "hot" => 60_000.0 * day,
                "mid" => 9_000.0 * day,
                "tail-a" if (10.0..12.0).contains(&hour) => 2_000.0,
                _ => 0.0,
            };
            out.push(Sample {
                ts: step * STEP_SECS,
                gpu: format!("n{g}"),
                gpu_type: (*gpu_type).to_owned(),
                pod: (*pod).to_owned(),
                model: (*model).to_owned(),
                tokens,
                ttft_ok: (tokens > 0.0).then_some(0.97),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn several_clusters_get_a_line_each_and_one_cluster_gets_none() {
        let at = |gpu: &str, pod: &str, tokens: f64| Sample {
            ts: 0,
            gpu: gpu.into(),
            gpu_type: "A100".into(),
            pod: pod.into(),
            model: if pod.is_empty() {
                String::new()
            } else {
                "m".into()
            },
            tokens,
            ttft_ok: Some(1.0),
        };
        let r = analyse(
            &[
                at("east/n/0", "east/a", 600.0),
                at("east/n/1", "", 0.0),
                at("west/n/0", "west/b", 300.0),
            ],
            0.3,
        );
        let step_hours = STEP_SECS as f64 / 3600.0;
        let (hours, working, per_hour) = r.by_cluster["east"];
        assert!((hours - 2.0 * step_hours).abs() < 1e-9 && (working - 0.5).abs() < 1e-9);
        assert!((per_hour - 600.0 / (2.0 * step_hours)).abs() < 1e-6);
        assert!((r.by_cluster["west"].1 - 1.0).abs() < 1e-9);
        assert!(analyse(&[at("n/0", "a", 1.0)], 0.3).by_cluster.is_empty());
    }

    #[test]
    fn drop_windows_removes_steps_that_overlap_a_load_test() {
        let at = |ts| Sample {
            ts,
            gpu: "g".into(),
            gpu_type: "t".into(),
            pod: String::new(),
            model: String::new(),
            tokens: 0.0,
            ttft_ok: None,
        };
        // A test from 1000 to 1100 touches the steps ending at 1200 (covers 900..1200) only.
        let kept = drop_windows(vec![at(900), at(1200), at(1500)], &[(1000, 1100)]);
        assert_eq!(kept.iter().map(|s| s.ts).collect::<Vec<_>>(), [900, 1500]);
    }

    #[test]
    fn every_gpu_step_lands_in_one_bucket() {
        let r = analyse(&demo(), 0.3);
        assert!(close(r.gpu_hours, 240.0));
        assert!(close(r.hours.values().sum::<f64>(), r.gpu_hours));
    }

    #[test]
    fn buckets_match_the_planted_waste() {
        let r = analyse(&demo(), 0.3);
        assert!(
            close(r.hours[&Bucket::Unallocated], 48.0),
            "2 of 10 GPUs have no pod"
        );
        assert!(
            close(r.hours[&Bucket::ColdModel], 46.0),
            "tail-b all day, tail-a 22 of 24 hours"
        );
        assert!(
            r.hours[&Bucket::SpareReplica] > 5.0,
            "hot-3 idles while the model is busy"
        );
        assert_eq!(r.cold_models[0].0, "tail-b");
    }

    #[test]
    fn slo_tokens_respect_latency_share() {
        let s = Sample {
            ts: 0,
            gpu: "g".into(),
            gpu_type: "t".into(),
            pod: "p".into(),
            model: "m".into(),
            tokens: 100.0,
            ttft_ok: Some(0.9),
        };
        let r = analyse(&[s], 0.3);
        assert!(close(r.slo_tokens, 90.0));
        assert_eq!(r.ttft_unknown_rows, 0);
    }

    #[test]
    fn p95_is_nearest_rank() {
        let mut v: Vec<f64> = (1..=100).map(f64::from).collect();
        assert!(close(p95(&mut v), 95.0));
        assert!(close(p95(&mut []), 0.0));
        assert!(close(p95(&mut [7.0]), 7.0));
    }
}
