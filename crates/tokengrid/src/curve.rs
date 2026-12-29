//! Stage 1: a capacity curve from a stepped load test.
//!
//! Input is the per-stage reports written by `inference-perf`
//! (`stage_N_lifecycle_metrics.json`). Capacity is the highest request rate at
//! which p95 time to first token still meets the target, interpolated between
//! the last passing step and the first failing one.

use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// A step counts as failed above this share of failed requests.
const MAX_ERROR_RATE: f64 = 0.01;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    /// Achieved requests per second.
    pub rate: f64,
    /// p95 time to first token, seconds.
    pub ttft_p95: f64,
    pub output_tokens_per_sec: f64,
    pub error_rate: f64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Curve {
    pub model: String,
    pub gpu_type: String,
    pub ttft_target: f64,
    pub points: Vec<Point>,
    /// Requests per second at the target. `None` when even the lowest step missed it.
    pub capacity_rps: Option<f64>,
    /// Output tokens per second at `capacity_rps`.
    pub capacity_tokens_per_sec: Option<f64>,
    /// True when no step missed the target: real capacity is at least this.
    pub lower_bound: bool,
}

#[derive(Deserialize)]
struct Stage {
    load_summary: Load,
    successes: Successes,
    failures: Count,
}
#[derive(Deserialize)]
struct Load {
    achieved_rate: f64,
}
#[derive(Deserialize)]
struct Count {
    count: f64,
}
#[derive(Deserialize)]
struct Successes {
    count: f64,
    latency: Option<Latency>,
    throughput: Option<Throughput>,
}
#[derive(Deserialize)]
struct Latency {
    time_to_first_token: Option<Quantiles>,
}
#[derive(Deserialize)]
struct Quantiles {
    p95: f64,
}
#[derive(Deserialize)]
struct Throughput {
    output_tokens_per_sec: f64,
}

/// Parse one `stage_N_lifecycle_metrics.json` body.
///
/// # Errors
/// When the body is not an inference-perf stage report.
pub fn parse_stage(body: &str) -> Result<Point> {
    let s: Stage = serde_json::from_str(body).context("not an inference-perf stage report")?;
    let total = s.successes.count + s.failures.count;
    Ok(Point {
        rate: s.load_summary.achieved_rate,
        // A step with no successful request has no latency: treat it as missing every target.
        ttft_p95: s
            .successes
            .latency
            .and_then(|l| l.time_to_first_token)
            .map_or(f64::INFINITY, |q| q.p95),
        output_tokens_per_sec: s
            .successes
            .throughput
            .map_or(0.0, |t| t.output_tokens_per_sec),
        error_rate: if total > 0.0 {
            s.failures.count / total
        } else {
            1.0
        },
    })
}

/// Read every stage report in an inference-perf output directory.
///
/// # Errors
/// When the directory cannot be read, holds no stage reports, or one is malformed.
pub fn read_dir(dir: &Path) -> Result<Vec<Point>> {
    let mut points = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if name.starts_with("stage_") && name.ends_with("_lifecycle_metrics.json") {
            let body = std::fs::read_to_string(&path)
                .with_context(|| format!("cannot read {}", path.display()))?;
            points.push(parse_stage(&body).with_context(|| path.display().to_string())?);
        }
    }
    if points.is_empty() {
        bail!(
            "no stage_N_lifecycle_metrics.json files in {}",
            dir.display()
        );
    }
    Ok(points)
}

#[must_use]
pub fn fit(model: &str, gpu_type: &str, ttft_target: f64, mut points: Vec<Point>) -> Curve {
    points.sort_by(|a, b| a.rate.total_cmp(&b.rate));
    let ok = |p: &Point| p.ttft_p95 <= ttft_target && p.error_rate <= MAX_ERROR_RATE;
    // Capacity ends at the FIRST failing step: a later step that happens to pass is noise.
    let first_bad = points.iter().position(|p| !ok(p));
    let last_good = match first_bad {
        Some(0) => None,
        Some(i) => points.get(i - 1),
        None => points.last(),
    };
    let (capacity_rps, capacity_tokens_per_sec) =
        match (last_good, first_bad.and_then(|i| points.get(i))) {
            (None, _) => (None, None),
            (Some(g), None) => (Some(g.rate), Some(g.output_tokens_per_sec)),
            (Some(g), Some(b)) => {
                // Linear in latency between the two steps. An errored or infinite step
                // gives no usable slope, so stay at the last passing step.
                let f = if b.ttft_p95.is_finite()
                    && b.ttft_p95 > g.ttft_p95
                    && b.error_rate <= MAX_ERROR_RATE
                {
                    ((ttft_target - g.ttft_p95) / (b.ttft_p95 - g.ttft_p95)).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let rps = g.rate + f * (b.rate - g.rate);
                let per_request = if g.rate > 0.0 {
                    g.output_tokens_per_sec / g.rate
                } else {
                    0.0
                };
                (Some(rps), Some(rps * per_request))
            }
        };
    Curve {
        model: model.to_owned(),
        gpu_type: gpu_type.to_owned(),
        ttft_target,
        capacity_rps,
        capacity_tokens_per_sec,
        lower_bound: first_bad.is_none(),
        points,
    }
}

/// Every curve (`*.json`, as written by `tokengrid curve`) in a directory.
///
/// # Errors
/// When the directory or a file cannot be read, or a file is not a curve.
pub fn load_dir(dir: &Path) -> Result<Vec<Curve>> {
    let mut curves = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "json") {
            let body = std::fs::read_to_string(&path)?;
            curves.push(
                serde_json::from_str(&body)
                    .with_context(|| format!("{} is not a curve", path.display()))?,
            );
        }
    }
    Ok(curves)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(rate: f64, ttft: f64) -> Point {
        Point {
            rate,
            ttft_p95: ttft,
            output_tokens_per_sec: rate * 100.0,
            error_rate: 0.0,
        }
    }

    #[test]
    fn interpolates_between_last_pass_and_first_fail() {
        // Target 0.5 s sits halfway between 0.3 s at 2 rps and 0.7 s at 4 rps.
        let c = fit("m", "g", 0.5, vec![p(4.0, 0.7), p(1.0, 0.2), p(2.0, 0.3)]);
        assert!((c.capacity_rps.unwrap() - 3.0).abs() < 1e-9);
        assert!((c.capacity_tokens_per_sec.unwrap() - 300.0).abs() < 1e-9);
        assert!(!c.lower_bound);
    }

    #[test]
    fn never_failing_is_a_lower_bound() {
        let c = fit("m", "g", 0.5, vec![p(1.0, 0.2), p(2.0, 0.3)]);
        assert_eq!(c.capacity_rps, Some(2.0));
        assert!(c.lower_bound);
    }

    #[test]
    fn failing_from_the_start_has_no_capacity() {
        let c = fit("m", "g", 0.1, vec![p(1.0, 0.2), p(2.0, 0.3)]);
        assert_eq!(c.capacity_rps, None);
    }

    #[test]
    fn a_later_passing_step_does_not_raise_capacity() {
        let c = fit("m", "g", 0.5, vec![p(1.0, 0.2), p(2.0, 0.9), p(3.0, 0.3)]);
        assert!(c.capacity_rps.unwrap() < 2.0);
    }

    #[test]
    fn errors_fail_a_step_and_give_no_slope() {
        let mut bad = p(2.0, 0.2);
        bad.error_rate = 0.5;
        let c = fit("m", "g", 0.5, vec![p(1.0, 0.2), bad]);
        assert_eq!(c.capacity_rps, Some(1.0));
    }

    #[test]
    fn parses_a_stage_report() {
        let body = r#"{"load_summary":{"achieved_rate":2.0},
            "successes":{"count":90,"latency":{"time_to_first_token":{"p95":0.4}},
                         "throughput":{"output_tokens_per_sec":200.0}},
            "failures":{"count":10}}"#;
        let pt = parse_stage(body).unwrap();
        assert!((pt.rate - 2.0).abs() < 1e-9);
        assert!((pt.ttft_p95 - 0.4).abs() < 1e-9);
        assert!((pt.error_rate - 0.1).abs() < 1e-9);
    }

    #[test]
    fn a_stage_with_no_successes_misses_every_target() {
        let body = r#"{"load_summary":{"achieved_rate":2.0},
            "successes":{"count":0,"latency":null,"throughput":null},"failures":{"count":5}}"#;
        let pt = parse_stage(body).unwrap();
        assert!(pt.ttft_p95.is_infinite());
        assert!((pt.error_rate - 1.0).abs() < 1e-9);
    }
}
