//! How long `place` takes as the fleet grows, and whether the answer is the proven
//! optimum or the greedy fallback. Synthetic fleets from a fixed seed:
//!
//! ```text
//! cargo run --release --example solve_time
//! ```
//!
//! Every model runs in up to three clusters on two GPU types, at about 60% of the
//! capacity it holds, so the placement has GPUs to give back.

use std::collections::BTreeMap;
use std::time::Instant;

use tokengrid::curve::Curve;
use tokengrid::place::{Method, place};
use tokengrid::{STEP_SECS, Sample};

const TYPES: [(&str, f64); 4] = [
    ("NVIDIA-T4", 0.53),
    ("NVIDIA-L4", 0.80),
    ("NVIDIA-A10G", 1.01),
    ("NVIDIA-L40S", 1.86),
];

/// A fixed sequence, so every run and every machine sees the same fleets.
struct Lcg(u64);
impl Lcg {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn fleet(clusters: u64, models: u64) -> (Vec<Sample>, Vec<Curve>) {
    let mut rng = Lcg(clusters * 1_000_003 + models);
    let (mut samples, mut curves) = (Vec::new(), Vec::new());
    let mut gpu = 0_u64;
    for m in 0..models {
        let model = format!("model-{m}");
        let types = [rng.below(4) as usize, rng.below(4) as usize];
        let mut slots = Vec::new();
        for t in types {
            if curves
                .iter()
                .any(|c: &Curve| c.model == model && c.gpu_type == TYPES[t].0)
            {
                continue;
            }
            let capacity = (400 + rng.below(2600)) as f64 * (1.0 + t as f64 * 0.5);
            curves.push(Curve {
                model: model.clone(),
                gpu_type: TYPES[t].0.to_owned(),
                ttft_target: 1.0,
                points: vec![],
                capacity_rps: None,
                capacity_tokens_per_sec: Some(capacity),
                lower_bound: false,
            });
            for _ in 0..clusters.min(3) {
                slots.push((rng.below(clusters), t, capacity, 1 + rng.below(4)));
            }
        }
        for (cluster, t, capacity, replicas) in slots {
            for _ in 0..replicas {
                gpu += 1;
                samples.push(Sample {
                    ts: 0,
                    gpu: format!("c{cluster}/node/{gpu}"),
                    gpu_type: TYPES[t].0.to_owned(),
                    pod: format!("c{cluster}/{model}-{gpu}"),
                    model: model.clone(),
                    tokens: capacity * 0.6 * STEP_SECS as f64,
                    ttft_ok: None,
                });
            }
        }
    }
    (samples, curves)
}

fn main() {
    let prices: BTreeMap<String, f64> = TYPES.iter().map(|(t, p)| ((*t).to_owned(), *p)).collect();
    println!("clusters models  GPUs  cover  method            seconds  $/hour now -> placed");
    for (clusters, models) in [
        (2, 10),
        (5, 50),
        (10, 200),
        (20, 500),
        (30, 1000),
        (50, 2000),
        (100, 5000),
    ] {
        let (samples, curves) = fleet(clusters, models);
        for cover in [false, true] {
            let start = Instant::now();
            let p = place(&samples, &curves, &prices, 0.2, None, cover);
            let secs = start.elapsed().as_secs_f64();
            let method = match (p.method, p.gap) {
                (Method::Exact, _) => "exact".to_owned(),
                (Method::Bounded, Some(g)) => format!("within {:.4}%", g * 100.0),
                _ => "greedy".to_owned(),
            };
            println!(
                "{clusters:>8} {models:>6} {:>5}  {cover:<5}  {method:<16}  {secs:>7.2}  {:.0} -> {:.0}",
                samples.len(),
                p.hourly_cost_now,
                p.hourly_cost_placed
            );
        }
    }
}
