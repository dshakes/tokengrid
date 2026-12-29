//! Stage 5: how many GPUs of each type are worth reserving.
//!
//! For each GPU type, count how many GPUs demand needed in every observed step.
//! The k-th GPU is worth reserving when it is needed for a larger share of the
//! time than the reserved price is of the on-demand price. Advice only: a
//! person decides what to buy.
//!
//! ponytail: history only, no growth forecast, and it assumes on-demand GPUs
//! can be had when needed. The window must cover a representative period.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use crate::curve::Curve;
use crate::{STEP_SECS, Sample};

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Price {
    pub reserved_hourly: f64,
    pub on_demand_hourly: f64,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Buy {
    pub gpu_type: String,
    /// GPUs seen in the window.
    pub held: usize,
    /// GPUs worth holding as reservations at these prices.
    pub reserve: usize,
    /// Most GPUs needed in any step.
    pub peak_needed: usize,
    /// Share of time the k-th GPU was needed, for k = 1..=`held`.
    pub needed_share: Vec<f64>,
    /// Cost per hour of the window as held, and as recommended (reserved plus on-demand overflow).
    pub hourly_cost_held: f64,
    pub hourly_cost_recommended: f64,
}

#[must_use]
pub fn buy(samples: &[Sample], curves: &[Curve], prices: &BTreeMap<String, Price>) -> Vec<Buy> {
    let capacity: HashMap<(&str, &str), f64> = curves
        .iter()
        .filter_map(|c| {
            Some((
                (c.model.as_str(), c.gpu_type.as_str()),
                c.capacity_tokens_per_sec.filter(|v| *v > 0.0)?,
            ))
        })
        .collect();
    let mut held: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    // (GPU type, step) -> model -> (tokens, GPUs that did work)
    #[allow(clippy::type_complexity)]
    let mut work: BTreeMap<(&str, i64), HashMap<&str, (f64, usize)>> = BTreeMap::new();
    for s in samples {
        held.entry(&s.gpu_type).or_default().insert(&s.gpu);
        let step = work.entry((&s.gpu_type, s.ts)).or_default();
        if !s.model.is_empty() && s.tokens > 0.0 {
            let e = step.entry(&s.model).or_default();
            e.0 += s.tokens;
            e.1 += 1;
        }
    }
    let mut needed: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for ((gpu_type, _), models) in &work {
        let n = models
            .iter()
            .map(
                |(model, (tokens, busy))| match capacity.get(&(*model, *gpu_type)) {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    Some(cap) => (tokens / STEP_SECS as f64 / cap).ceil() as usize,
                    // Unmeasured: assume every GPU that did work was needed.
                    None => *busy,
                },
            )
            .sum();
        needed.entry(gpu_type).or_default().push(n);
    }
    let mut out = Vec::new();
    for (gpu_type, price) in prices {
        let Some(steps) = needed.get(gpu_type.as_str()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let held = held.get(gpu_type.as_str()).map_or(0, BTreeSet::len);
        let peak = steps.iter().copied().max().unwrap_or(0);
        #[allow(clippy::cast_precision_loss)]
        let share =
            |k: usize| steps.iter().filter(|n| **n >= k).count() as f64 / steps.len() as f64;
        let break_even = price.reserved_hourly / price.on_demand_hourly;
        let reserve = (1..=peak).take_while(|k| share(*k) >= break_even).count();
        #[allow(clippy::cast_precision_loss)]
        let overflow: f64 = ((reserve + 1)..=peak).map(share).sum();
        #[allow(clippy::cast_precision_loss)]
        out.push(Buy {
            gpu_type: gpu_type.clone(),
            held,
            reserve,
            peak_needed: peak,
            needed_share: (1..=held.max(peak)).map(share).collect(),
            hourly_cost_held: held as f64 * price.reserved_hourly,
            hourly_cost_recommended: reserve as f64 * price.reserved_hourly
                + overflow * price.on_demand_hourly,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(ts: i64, gpu: &str, tokens: f64) -> Sample {
        Sample {
            ts,
            gpu: gpu.into(),
            gpu_type: "A100".into(),
            pod: format!("p-{gpu}"),
            model: "m".into(),
            tokens,
            ttft_ok: None,
        }
    }
    fn prices(reserved: f64, on_demand: f64) -> BTreeMap<String, Price> {
        BTreeMap::from([(
            "A100".to_owned(),
            Price {
                reserved_hourly: reserved,
                on_demand_hourly: on_demand,
            },
        )])
    }
    /// Four GPUs held; unmeasured model; one is always busy, a second half the time, a third a tenth.
    fn fleet() -> Vec<Sample> {
        (0..10)
            .flat_map(|i| {
                let on = |yes: bool| if yes { 10.0 } else { 0.0 };
                [
                    s(i * 300, "0", 10.0),
                    s(i * 300, "1", on(i < 5)),
                    s(i * 300, "2", on(i == 0)),
                    s(i * 300, "3", 0.0),
                ]
            })
            .collect()
    }

    #[test]
    fn reserves_only_gpus_needed_more_often_than_the_price_ratio() {
        // Reserved is 40% of on-demand: worth it for GPUs needed at least 40% of the time.
        let b = &buy(&fleet(), &[], &prices(2.0, 5.0))[0];
        assert_eq!((b.held, b.reserve, b.peak_needed), (4, 2, 3));
        assert_eq!(b.needed_share, [1.0, 0.5, 0.1, 0.0]);
        assert!((b.hourly_cost_held - 8.0).abs() < 1e-9);
        assert!((b.hourly_cost_recommended - 4.5).abs() < 1e-9); // 2 reserved + 10% of one on-demand
    }

    #[test]
    fn cheap_reservations_cover_the_peak() {
        assert_eq!(buy(&fleet(), &[], &prices(0.4, 5.0))[0].reserve, 3);
    }

    #[test]
    fn a_measured_curve_replaces_the_busy_gpu_count() {
        let curve = Curve {
            model: "m".into(),
            gpu_type: "A100".into(),
            ttft_target: 1.0,
            points: vec![],
            capacity_rps: Some(1.0),
            capacity_tokens_per_sec: Some(10.0),
            lower_bound: false,
        };
        // 10 tokens over 300 s on each of 3 GPUs is 0.1 tokens/s: one GPU is enough.
        let b = &buy(&fleet(), &[curve], &prices(2.0, 5.0))[0];
        assert_eq!((b.reserve, b.peak_needed), (1, 1));
    }

    #[test]
    fn a_gpu_type_with_no_price_is_left_out() {
        assert!(buy(&fleet(), &[], &BTreeMap::new()).is_empty());
    }
}
