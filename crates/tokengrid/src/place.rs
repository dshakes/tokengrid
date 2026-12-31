//! Stage 5: place every measured model across clusters and GPU types.
//!
//! A slot is one model on one GPU type in one cluster, and exists only where a
//! workload for it has run: Tokengrid scales what is there, it creates nothing.
//! Each model's expected demand goes to its cheapest slots per token first.
//!
//! With `cover`, each model also keeps enough capacity outside any one cluster to
//! carry its demand if that cluster is lost.
//!
//! ponytail: greedy, largest model first, one GPU per replica. A solver replaces
//! this when the greedy answer is shown to cost more than the solved one.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::Serialize;

use crate::advise::{Action, Advice, Change};
use crate::curve::Curve;
use crate::forecast::Forecast;
use crate::{STEP_SECS, Sample};

#[derive(Debug, Serialize)]
pub struct Placement {
    /// One advice file per cluster, for that cluster's own `apply`.
    pub clusters: BTreeMap<String, Advice>,
    /// Share of each model's traffic per cluster, out of 100, for the gateway in front.
    pub weights: BTreeMap<String, BTreeMap<String, u32>>,
    /// Tokens per second that no measured slot had room for.
    pub unplaced: BTreeMap<String, f64>,
    /// With cover asked for: tokens per second each model would still lose with its
    /// largest cluster gone, because no other cluster had a slot with room.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub uncovered: BTreeMap<String, f64>,
    pub hourly_cost_now: f64,
    pub hourly_cost_placed: f64,
}

/// `cluster/name` as written by a multi-cluster read; one cluster has no prefix.
fn split(name: &str) -> (&str, &str) {
    name.split_once('/').unwrap_or(("", name))
}

/// (cluster, model, GPU type)
type Slot<'a> = (&'a str, &'a str, &'a str);

/// `prices` is the hourly cost of one GPU by type; a missing type costs 1.
/// `cover` keeps each model's demand (without headroom) servable with any one
/// cluster gone.
#[must_use]
#[allow(
    clippy::too_many_lines,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn place(
    samples: &[Sample],
    curves: &[Curve],
    prices: &BTreeMap<String, f64>,
    headroom: f64,
    forecast: Option<Forecast>,
    cover: bool,
) -> Placement {
    let latest = samples.iter().map(|s| s.ts).max().unwrap_or(0);
    let first = samples.iter().map(|s| s.ts).min().unwrap_or(0);
    let mut series: BTreeMap<&str, HashMap<i64, f64>> = BTreeMap::new();
    let mut held: BTreeMap<Slot, BTreeSet<&str>> = BTreeMap::new();
    let mut pods: BTreeMap<Slot, (i64, BTreeSet<&str>)> = BTreeMap::new();
    let mut inventory: BTreeMap<(&str, &str), BTreeSet<&str>> = BTreeMap::new();
    let mut free: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for s in samples {
        // A GPU is `node/index`, or `cluster/node/index` from a multi-cluster read.
        // Found on real GPUs: with one cluster the node name was taken for a cluster.
        let cluster = if s.gpu.matches('/').count() >= 2 {
            split(&s.gpu).0
        } else {
            ""
        };
        let site = (cluster, s.gpu_type.as_str());
        if s.ts == latest && inventory.entry(site).or_default().insert(&s.gpu) && s.pod.is_empty() {
            *free.entry(site).or_default() += 1;
        }
        if s.model.is_empty() {
            continue;
        }
        let slot = (cluster, s.model.as_str(), s.gpu_type.as_str());
        *series.entry(&s.model).or_default().entry(s.ts).or_default() += s.tokens;
        let now = held.entry(slot).or_default();
        if s.ts == latest {
            now.insert(&s.gpu);
        }
        let last = pods.entry(slot).or_default();
        if s.ts > last.0 {
            *last = (s.ts, BTreeSet::new());
        }
        if s.ts == last.0 {
            last.1.insert(split(&s.pod).1);
        }
    }
    let capacity = |slot: &Slot| {
        curves
            .iter()
            .find(|c| c.model == slot.1 && c.gpu_type == slot.2)
            .and_then(|c| c.capacity_tokens_per_sec)
            .filter(|c| *c > 0.0)
    };
    let price = |gpu_type: &str| prices.get(gpu_type).copied().unwrap_or(1.0);
    let demand = |model: &str| {
        let by_step = &series[model];
        let peak = by_step.values().copied().fold(0.0, f64::max);
        forecast
            .and_then(|f| f.peak(by_step, first, latest))
            .unwrap_or(peak)
            / STEP_SECS as f64
    };

    let mut models: BTreeMap<&str, Vec<Slot>> = BTreeMap::new();
    for slot in held.keys() {
        models.entry(slot.1).or_default().push(*slot);
    }
    let mut order: Vec<(&str, f64)> = models.keys().map(|m| (*m, demand(m))).collect();
    order.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
    // GPUs this placement may hand out: idle ones, and those of every model it re-places or sleeps.
    let movable = |m: &str, d: f64| d <= 0.0 || models[m].iter().all(|s| capacity(s).is_some());
    for (model, d) in &order {
        if movable(model, *d) {
            for slot in &models[model] {
                *free.entry((slot.0, slot.2)).or_default() += held[slot].len();
            }
        }
    }

    let mut proposed: BTreeMap<Slot, Option<usize>> = BTreeMap::new();
    let mut unplaced = BTreeMap::new();
    let mut uncovered = BTreeMap::new();
    for (model, d) in &order {
        let mut ranked = models[model].clone();
        if !movable(model, *d) {
            proposed.extend(ranked.into_iter().map(|s| (s, None)));
            continue;
        }
        let per_token = |s: &Slot| capacity(s).map_or(f64::MAX, |c| price(s.2) / c);
        ranked.sort_by(|a, b| {
            per_token(a)
                .total_cmp(&per_token(b))
                .then(held[b].len().cmp(&held[a].len()))
                .then(a.cmp(b))
        });
        let mut left = d * (1.0 + headroom);
        for slot in ranked.clone() {
            let room = free.entry((slot.0, slot.2)).or_default();
            let n = match capacity(&slot) {
                Some(c) if left > 1e-9 => {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let n = ((left / c).ceil() as usize).min(*room);
                    left -= n as f64 * c;
                    n
                }
                _ => 0,
            };
            *room -= n;
            proposed.insert(slot, Some(n));
        }
        if left > 1e-9 {
            unplaced.insert((*model).to_owned(), left);
        }
        // Cover: add replicas, cheapest per token first, outside whichever cluster
        // holds the most, until the rest can carry the demand without it.
        loop {
            if !cover || *d <= 0.0 {
                break;
            }
            let mut by_cluster: BTreeMap<&str, f64> = BTreeMap::new();
            for slot in &ranked {
                if let (Some(Some(n)), Some(c)) = (proposed.get(slot), capacity(slot)) {
                    *by_cluster.entry(slot.0).or_default() += *n as f64 * c;
                }
            }
            let total: f64 = by_cluster.values().sum();
            let Some((worst, most)) = by_cluster
                .iter()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .map(|(c, v)| (*c, *v))
            else {
                break;
            };
            let short = d - (total - most);
            if short <= 1e-9 {
                break;
            }
            let Some(slot) = ranked.iter().find(|s| {
                s.0 != worst
                    && capacity(s).is_some()
                    && free.get(&(s.0, s.2)).is_some_and(|r| *r > 0)
            }) else {
                uncovered.insert((*model).to_owned(), short);
                break;
            };
            *free.entry((slot.0, slot.2)).or_default() -= 1;
            let n = proposed.entry(*slot).or_insert(Some(0));
            *n = Some(n.unwrap_or(0) + 1);
        }
    }

    let mut out = Placement {
        clusters: BTreeMap::new(),
        weights: BTreeMap::new(),
        unplaced,
        uncovered,
        hourly_cost_now: 0.0,
        hourly_cost_placed: 0.0,
    };
    let demands: HashMap<&str, f64> = order.into_iter().collect();
    for (slot, to) in &proposed {
        let (cluster, model, gpu_type) = *slot;
        let current = held[slot].len();
        let d = demands[model];
        let action = match to {
            None => Action::Unmeasured,
            Some(0) if d <= 0.0 => Action::Sleep,
            Some(n) if current == 0 && *n > 0 => Action::Wake,
            Some(n) => match n.cmp(&current) {
                std::cmp::Ordering::Less => Action::ScaleDown,
                std::cmp::Ordering::Equal => Action::Keep,
                std::cmp::Ordering::Greater => Action::ScaleUp,
            },
        };
        let planned = to.unwrap_or(current);
        out.hourly_cost_now += current as f64 * price(gpu_type);
        out.hourly_cost_placed += planned as f64 * price(gpu_type);
        let advice = out
            .clusters
            .entry(cluster.to_owned())
            .or_insert_with(|| Advice {
                headroom,
                changes: Vec::new(),
                gpus_freed: 0,
                gpus: inventory
                    .iter()
                    .filter(|((c, _), _)| *c == cluster)
                    .map(|((_, t), gpus)| ((*t).to_owned(), gpus.len()))
                    .collect(),
            });
        advice.gpus_freed +=
            i64::try_from(current).unwrap_or(0) - i64::try_from(planned).unwrap_or(0);
        advice.changes.push(Change {
            model: model.to_owned(),
            gpu_type: gpu_type.to_owned(),
            action,
            current,
            pods: pods[slot].1.iter().map(|p| (*p).to_owned()).collect(),
            proposed: *to,
            peak_tokens_per_sec: d,
            forecast_tokens_per_sec: None,
            ahead_tokens_per_sec: None,
            learned_season_secs: None,
            learned_margin_tokens_per_sec: None,
            capacity_tokens_per_sec: capacity(slot),
        });
        if let (Some(n), Some(c)) = (to, capacity(slot)) {
            *out.weights
                .entry(model.to_owned())
                .or_default()
                .entry(cluster.to_owned())
                .or_default() += (*n as f64 * c) as u32;
        }
    }
    // Capacity placed per cluster becomes a share out of 100.
    for shares in out.weights.values_mut() {
        let total: u32 = shares.values().sum();
        for share in shares.values_mut() {
            *share = if total == 0 {
                0
            } else {
                (f64::from(*share) * 100.0 / f64::from(total)).round() as u32
            };
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(gpu: &str, gpu_type: &str, model: &str, tokens: f64) -> Sample {
        Sample {
            ts: 0,
            gpu: gpu.to_owned(),
            gpu_type: gpu_type.to_owned(),
            pod: if model.is_empty() {
                String::new()
            } else {
                format!("{gpu}-pod")
            },
            model: model.to_owned(),
            tokens,
            ttft_ok: None,
        }
    }

    fn curve(model: &str, gpu_type: &str, cap: f64) -> Curve {
        Curve {
            model: model.to_owned(),
            gpu_type: gpu_type.to_owned(),
            ttft_target: 1.0,
            points: vec![],
            capacity_rps: None,
            capacity_tokens_per_sec: Some(cap),
            lower_bound: false,
        }
    }

    fn to(p: &Placement, cluster: &str, model: &str, gpu_type: &str) -> (usize, Option<usize>) {
        let c = p.clusters[cluster]
            .changes
            .iter()
            .find(|c| c.model == model && c.gpu_type == gpu_type)
            .unwrap();
        (c.current, c.proposed)
    }

    #[test]
    fn fills_the_cheapest_gpu_type_per_token_first_and_overflows_to_the_next() {
        // 250 tokens/s. L40S: 100/s at 0.5 an hour. A100: 200/s at 2 an hour.
        let s = vec![
            sample("a0", "A100", "m", 50_000.0),
            sample("a1", "A100", "m", 25_000.0),
            sample("l0", "L40S", "m", 0.0),
            sample("l1", "L40S", "", 0.0),
        ];
        let prices = [("A100".to_owned(), 2.0), ("L40S".to_owned(), 0.5)].into();
        let p = place(
            &s,
            &[curve("m", "A100", 200.0), curve("m", "L40S", 100.0)],
            &prices,
            0.0,
            None,
            false,
        );
        assert_eq!(to(&p, "", "m", "L40S"), (1, Some(2)));
        assert_eq!(to(&p, "", "m", "A100"), (2, Some(1)));
        assert!(
            (p.hourly_cost_now - 4.5).abs() < 1e-9 && (p.hourly_cost_placed - 3.0).abs() < 1e-9
        );
        assert!(p.unplaced.is_empty());
    }

    #[test]
    fn gathers_a_model_into_one_cluster_and_points_the_gateway_there() {
        // 300 tokens/s over four GPUs rated 200: two are enough.
        let s: Vec<Sample> = ["east/n/0", "east/n/1", "west/n/0", "west/n/1"]
            .iter()
            .map(|g| sample(g, "A100", "m", 22_500.0))
            .collect();
        let p = place(
            &s,
            &[curve("m", "A100", 200.0)],
            &BTreeMap::new(),
            0.0,
            None,
            false,
        );
        assert_eq!(to(&p, "east", "m", "A100"), (2, Some(2)));
        assert_eq!(to(&p, "west", "m", "A100"), (2, Some(0)));
        assert_eq!(
            p.weights["m"],
            [("east".to_owned(), 100), ("west".to_owned(), 0)].into()
        );
        assert_eq!(
            p.clusters["west"].changes[0].pods,
            vec!["n/0-pod", "n/1-pod"]
        );
        assert_eq!(p.clusters["west"].gpus_freed, 2);
    }

    #[test]
    fn cover_keeps_the_demand_servable_with_any_one_cluster_gone() {
        // 300 tokens/s, GPUs rated 200. East is cheaper and has four; west has two.
        let gpus = [
            "east/n/0", "east/n/1", "east/n/2", "east/n/3", "west/n/0", "west/n/1",
        ];
        let s: Vec<Sample> = gpus
            .iter()
            .map(|g| {
                let t = if g.starts_with("east") {
                    "L40S"
                } else {
                    "A100"
                };
                sample(g, t, "m", 15_000.0)
            })
            .collect();
        let curves = [curve("m", "L40S", 200.0), curve("m", "A100", 200.0)];
        let prices: BTreeMap<String, f64> =
            [("L40S".to_owned(), 1.0), ("A100".to_owned(), 2.0)].into();
        let plain = place(&s, &curves, &prices, 0.0, None, false);
        assert_eq!(to(&plain, "east", "m", "L40S"), (4, Some(2)));
        assert_eq!(to(&plain, "west", "m", "A100"), (2, Some(0)));
        // Covered: west alone must carry 300, so it keeps both of its GPUs.
        let covered = place(&s, &curves, &prices, 0.0, None, true);
        assert_eq!(to(&covered, "east", "m", "L40S"), (4, Some(2)));
        assert_eq!(to(&covered, "west", "m", "A100"), (2, Some(2)));
        assert!(covered.uncovered.is_empty());
        assert_eq!(covered.weights["m"]["east"], 50);
        // One GPU fewer in west (so 250 tokens/s): it can carry 200, and the plan says so.
        let p = place(&s[..5], &curves, &prices, 0.0, None, true);
        assert_eq!(to(&p, "west", "m", "A100"), (1, Some(1)));
        assert!((p.uncovered["m"] - 50.0).abs() < 1e-9);
    }

    #[test]
    fn an_unmeasured_model_keeps_its_gpus_and_reports_what_did_not_fit() {
        // `u` has no curve and holds one of two GPUs; `m` needs two and gets one.
        let s = vec![
            sample("g0", "A100", "u", 9_000.0),
            sample("g1", "A100", "m", 90_000.0),
        ];
        let p = place(
            &s,
            &[curve("m", "A100", 200.0)],
            &BTreeMap::new(),
            0.0,
            None,
            false,
        );
        assert_eq!(to(&p, "", "u", "A100"), (1, None));
        assert_eq!(to(&p, "", "m", "A100"), (1, Some(1)));
        assert!((p.unplaced["m"] - 100.0).abs() < 1e-9);
    }
}
