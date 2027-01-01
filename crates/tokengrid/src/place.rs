//! Stage 5: place every measured model across clusters and GPU types.
//!
//! A slot is one model on one GPU type in one cluster, and exists only where a
//! workload for it has run: Tokengrid scales what is there, it creates nothing.
//! Each model's expected demand goes to its cheapest slots per token first.
//!
//! With `cover`, each model also keeps enough capacity outside any one cluster to
//! carry its demand if that cluster is lost.
//!
//! The replica counts come from an integer program (microlp) that minimises the
//! hourly cost over all models at once; one GPU per replica. A greedy pass,
//! largest model first, runs before it: its answer is kept when it serves
//! everything at no more than the optimum, and is the fallback when the program
//! is infeasible or the solver does not prove an optimum within its limits.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use microlp::{
    ComparisonOp, OptimizationDirection, Problem, SolutionStatus, SolveOptions, Variable,
};
use serde::Serialize;

use crate::advise::{Action, Advice, Change};
use crate::curve::Curve;
use crate::forecast::Forecast;
use crate::{STEP_SECS, Sample};

/// Which algorithm the placement's replica counts come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Method {
    /// The solver proved no placement meeting every constraint costs less.
    Exact,
    /// The solver's best placement when a limit stopped it short of the proof;
    /// [`Placement::gap`] bounds what it can cost over the optimum.
    Bounded,
    /// The solver found none; this is the greedy best effort.
    Greedy,
}

#[derive(Debug, Serialize)]
pub struct Placement {
    pub method: Method,
    /// With [`Method::Bounded`]: the placement costs at most this share more than
    /// the optimum (0.01 is 1%).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gap: Option<f64>,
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

/// A slot the solver may put replicas in.
struct Candidate<'a> {
    slot: Slot<'a>,
    capacity: f64,
    /// Per replica: the GPU price times the GPUs one replica holds.
    price: f64,
    held: usize,
    /// GPUs one replica holds.
    gpus: usize,
}

/// A re-placeable model with demand, in tokens per second without headroom.
struct Need<'a> {
    demand: f64,
    slots: Vec<Candidate<'a>>,
}

/// Bounds on the branch and bound, so a hard instance falls back to greedy
/// instead of stalling the caller. The node limit is the deterministic one.
const NODE_LIMIT: u64 = 20_000;
// Wall-clock, so it depends on the machine: generous, and out of the way in tests, where a
// loaded CI runner once took longer than a second on a tiny fleet.
const TIME_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 120 } else { 5 });

/// Replicas per slot at the least hourly cost: at most `free` GPUs per cluster
/// and type, each demand (plus headroom) met, and with `cover` each demand also
/// met without any one cluster. The search starts from `start` when given. With
/// the replicas, `None` when no placement costs less, or the share it may cost
/// over the optimum when a limit stopped the proof. Errors when there is none.
///
/// ponytail: one program for the whole fleet, so one model that cannot be met
/// leaves every model to greedy. Solve with shortfall variables if that bites.
fn exact<'a>(
    needs: &[Need<'a>],
    free: &BTreeMap<(&str, &str), usize>,
    headroom: f64,
    cover: bool,
    start: Option<&BTreeMap<Slot<'a>, usize>>,
) -> Result<(BTreeMap<Slot<'a>, usize>, Option<f64>)> {
    let gpus = |site: (&str, &str)| {
        i32::try_from(free.get(&site).copied().unwrap_or(0)).context("too many GPUs in one cluster")
    };
    let mut problem = Problem::new(OptimizationDirection::Minimize);
    let mut sites: BTreeMap<(&str, &str), Vec<(Variable, f64)>> = BTreeMap::new();
    let mut vars: Vec<(Slot<'a>, Variable)> = Vec::new();
    // A first answer for the solver to improve on.
    let mut hint: Vec<(Variable, f64)> = Vec::new();
    for need in needs {
        let mut own: Vec<(&str, Variable, f64)> = Vec::new();
        for c in &need.slots {
            if !(c.price.is_finite() && c.price >= 0.0) {
                bail!("price {} of {} is not usable", c.price, c.slot.2);
            }
            let site = (c.slot.0, c.slot.2);
            let each = i32::try_from(c.gpus.max(1)).context("too many GPUs in one replica")?;
            let room = gpus(site)? / each;
            // A free GPU would otherwise be handed out without limit.
            let cost = c.price.max(1e-6);
            // Replicas already running are a hair cheaper than new ones, so
            // that among equal optima the one moving least wins.
            let held = i32::try_from(c.held).unwrap_or(room).min(room);
            let mut given = start
                .and_then(|s| s.get(&c.slot))
                .and_then(|n| i32::try_from(*n).ok())
                .unwrap_or(0);
            for (most, cost) in [(held, cost * (1.0 - 1e-6)), (room, cost)] {
                let var = problem.add_integer_var(cost, (0.0, f64::from(most)));
                hint.push((var, f64::from(given.min(most))));
                given -= given.min(most);
                sites.entry(site).or_default().push((var, f64::from(each)));
                own.push((c.slot.0, var, c.capacity));
                vars.push((c.slot, var));
            }
        }
        // Each row is scaled to "at least 1". A replica bigger than the whole
        // demand counts as 1, which is the same for integers and keeps the
        // coefficients in range.
        let mut at_least = |tokens: f64, without: Option<&str>| -> Result<()> {
            if !tokens.is_finite() {
                bail!("demand {tokens} is not finite");
            }
            if tokens <= 1e-9 {
                return Ok(());
            }
            let row: Vec<(Variable, f64)> = own
                .iter()
                .filter(|(cluster, ..)| Some(*cluster) != without)
                .map(|(_, var, capacity)| (*var, (capacity / tokens).min(1.0)))
                .collect();
            if row.is_empty() {
                bail!("no slot can serve the demand");
            }
            problem.add_constraint(row.as_slice(), ComparisonOp::Ge, 1.0);
            Ok(())
        };
        at_least(need.demand * (1.0 + headroom), None)?;
        if cover {
            let clusters: BTreeSet<&str> = need.slots.iter().map(|c| c.slot.0).collect();
            for cluster in clusters {
                at_least(need.demand, Some(cluster))?;
            }
        }
    }
    if vars.is_empty() {
        return Ok((BTreeMap::new(), None));
    }
    for (site, row) in &sites {
        problem.add_constraint(row.as_slice(), ComparisonOp::Le, f64::from(gpus(*site)?));
    }
    let mut options = SolveOptions::default();
    options.node_limit = Some(NODE_LIMIT);
    options.time_limit = Some(TIME_LIMIT);
    options.warm_start = start.map(|_| hint);
    let outcome = problem
        .solve_with(options)
        .context("solving the placement")?;
    let stopped = outcome.termination_reason();
    let solution = outcome
        .into_solution()
        .ok()
        .with_context(|| format!("the solver stopped with no placement ({stopped:?})"))?;
    // Stopped at a limit: the answer is valid, and the gap bounds what it can cost
    // over the optimum. Found by examples/solve_time.rs: near-equal costs kept a
    // ten-model fleet from ever being proven, and its answer was thrown away.
    let gap = if solution.status() == SolutionStatus::Optimal {
        None
    } else {
        Some(
            solution
                .gap()
                .filter(|g| g.is_finite())
                .context("the solver gave no bound")?,
        )
    };
    let mut replicas = BTreeMap::new();
    for (slot, var) in vars {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let n = solution.var_value(var).round().max(0.0) as usize;
        *replicas.entry(slot).or_default() += n;
    }
    Ok((replicas, gap))
}

/// `prices` is the hourly cost of one GPU by type; a missing type costs 1.
/// `cover` keeps each model's demand (without headroom) servable with any one
/// cluster gone.
#[must_use]
pub fn place(
    samples: &[Sample],
    curves: &[Curve],
    prices: &BTreeMap<String, f64>,
    headroom: f64,
    forecast: Option<Forecast>,
    cover: bool,
) -> Placement {
    solve(samples, curves, prices, headroom, forecast, cover, true)
}

/// [`place`], or the greedy pass alone when `use_solver` is off.
#[allow(
    clippy::too_many_lines,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn solve(
    samples: &[Sample],
    curves: &[Curve],
    prices: &BTreeMap<String, f64>,
    headroom: f64,
    forecast: Option<Forecast>,
    cover: bool,
    use_solver: bool,
) -> Placement {
    let latest = samples.iter().map(|s| s.ts).max().unwrap_or(0);
    let first = samples.iter().map(|s| s.ts).min().unwrap_or(0);
    let mut series: BTreeMap<&str, HashMap<i64, f64>> = BTreeMap::new();
    let mut held: BTreeMap<Slot, BTreeSet<&str>> = BTreeMap::new();
    // The pods of the last step a slot was seen at, and the GPUs they held then.
    let mut pods: BTreeMap<Slot, (i64, BTreeSet<&str>, BTreeSet<&str>)> = BTreeMap::new();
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
            *last = (s.ts, BTreeSet::new(), BTreeSet::new());
        }
        if s.ts == last.0 {
            last.1.insert(split(&s.pod).1);
            last.2.insert(&s.gpu);
        }
    }
    let capacity = |slot: &Slot| {
        curves
            .iter()
            .find(|c| c.model == slot.1 && c.gpu_type == slot.2)
            .and_then(|c| c.capacity_tokens_per_sec)
            .filter(|c| *c > 0.0)
    };
    // GPUs one replica holds, and replicas running now. Found on real GPUs: a replica
    // spanning two GPUs was counted as two.
    let per = |slot: &Slot| {
        pods.get(slot)
            .map_or(1, |p| p.2.len().div_ceil(p.1.len().max(1)).max(1))
    };
    let running = |slot: &Slot| held[slot].len() / per(slot);
    let price = |slot: &Slot| prices.get(slot.2).copied().unwrap_or(1.0) * per(slot) as f64;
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

    let needs: Vec<Need> = order
        .iter()
        .filter(|(model, d)| *d > 0.0 && movable(model, *d))
        .map(|(model, d)| Need {
            demand: *d,
            slots: models[model]
                .iter()
                .filter_map(|s| {
                    Some(Candidate {
                        slot: *s,
                        capacity: capacity(s)?,
                        price: price(s),
                        held: running(s),
                        gpus: per(s),
                    })
                })
                .collect(),
        })
        .collect();
    let pool = free.clone();

    let mut proposed: BTreeMap<Slot, Option<usize>> = BTreeMap::new();
    let mut unplaced = BTreeMap::new();
    let mut uncovered = BTreeMap::new();
    for (model, d) in &order {
        let mut ranked = models[model].clone();
        if !movable(model, *d) {
            proposed.extend(ranked.into_iter().map(|s| (s, None)));
            continue;
        }
        let per_token = |s: &Slot| capacity(s).map_or(f64::MAX, |c| price(s) / c);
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
                    let n = ((left / c).ceil() as usize).min(*room / per(&slot));
                    left -= n as f64 * c;
                    n
                }
                _ => 0,
            };
            *room -= n * per(&slot);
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
                    && free.get(&(s.0, s.2)).is_some_and(|r| *r >= per(s))
            }) else {
                uncovered.insert((*model).to_owned(), short);
                break;
            };
            *free.entry((slot.0, slot.2)).or_default() -= per(slot);
            let n = proposed.entry(*slot).or_insert(Some(0));
            *n = Some(n.unwrap_or(0) + 1);
        }
    }

    let mut method = Method::Greedy;
    let mut bound = None;
    // Greedy's answer for the solver to start from, when it placed everything.
    let whole: Option<BTreeMap<Slot, usize>> =
        (unplaced.is_empty() && uncovered.is_empty()).then(|| {
            proposed
                .iter()
                .filter_map(|(slot, n)| Some((*slot, (*n)?)))
                .collect()
        });
    if use_solver {
        // A panic inside the solver must not take the controller down: greedy stands.
        let solved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            exact(&needs, &pool, headroom, cover, whole.as_ref())
        }))
        .unwrap_or_else(|_| Err(anyhow::anyhow!("the solver panicked")));
        match solved {
            Ok((replicas, gap)) => {
                method = if gap.is_some() {
                    Method::Bounded
                } else {
                    Method::Exact
                };
                bound = gap;
                let count = |slot: &Slot| replicas.get(slot).copied().unwrap_or(0);
                let (mut greedy_cost, mut exact_cost) = (0.0, 0.0);
                for (slot, n) in &proposed {
                    if let Some(n) = n {
                        greedy_cost += *n as f64 * price(slot);
                        exact_cost += count(slot) as f64 * price(slot);
                    }
                }
                // Greedy's own choice stands when it is already optimal.
                let short = !unplaced.is_empty() || !uncovered.is_empty();
                if short || greedy_cost > exact_cost + 1e-9 {
                    for (slot, n) in &mut proposed {
                        if let Some(n) = n {
                            *n = count(slot);
                        }
                    }
                    unplaced.clear();
                    uncovered.clear();
                }
            }
            Err(e) => eprintln!("place: using the greedy placement: {e:#}"),
        }
    }

    let mut out = Placement {
        method,
        gap: bound,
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
        let current = running(slot);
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
        out.hourly_cost_now += current as f64 * price(slot);
        out.hourly_cost_placed += planned as f64 * price(slot);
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
        advice.gpus_freed += (i64::try_from(current).unwrap_or(0)
            - i64::try_from(planned).unwrap_or(0))
            * i64::try_from(per(slot)).unwrap_or(1);
        advice.changes.push(Change {
            model: model.to_owned(),
            gpu_type: gpu_type.to_owned(),
            action,
            current,
            gpus_per_replica: per(slot),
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
    fn a_replica_spanning_two_gpus_takes_two_from_the_pool() {
        // One replica on two A100s serving 150 tokens/s; 100 per replica; two idle GPUs.
        let mut s = vec![
            sample("a0", "A100", "m", 45_000.0),
            sample("a1", "A100", "m", 0.0),
            sample("a2", "A100", "", 0.0),
            sample("a3", "A100", "", 0.0),
            sample("a4", "A100", "", 0.0),
        ];
        s[1].pod = s[0].pod.clone();
        let prices = [("A100".to_owned(), 2.0)].into();
        for solver in [false, true] {
            let p = solve(
                &s,
                &[curve("m", "A100", 100.0)],
                &prices,
                0.0,
                None,
                false,
                solver,
            );
            // Two replicas, four GPUs; the fifth GPU cannot hold half a replica.
            assert_eq!(to(&p, "", "m", "A100"), (1, Some(2)), "solver {solver}");
            let a = &p.clusters[""];
            assert_eq!((a.changes[0].gpus_per_replica, a.gpus_freed), (2, -2));
            assert!(
                (p.hourly_cost_now - 4.0).abs() < 1e-9 && (p.hourly_cost_placed - 8.0).abs() < 1e-9
            );
            assert!(p.unplaced.is_empty());
        }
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
        let curves = [curve("m", "A100", 200.0), curve("m", "L40S", 100.0)];
        let p = solve(&s, &curves, &prices, 0.0, None, false, false);
        assert_eq!(to(&p, "", "m", "L40S"), (1, Some(2)));
        assert_eq!(to(&p, "", "m", "A100"), (2, Some(1)));
        assert!(
            (p.hourly_cost_now - 4.5).abs() < 1e-9 && (p.hourly_cost_placed - 3.0).abs() < 1e-9
        );
        assert!(p.unplaced.is_empty());
        // Greedy buys 400 tokens/s for 250; one of each is 300, and cheaper.
        let p = place(&s, &curves, &prices, 0.0, None, false);
        assert_eq!(p.method, Method::Exact);
        assert_eq!(to(&p, "", "m", "L40S"), (1, Some(1)));
        assert_eq!(to(&p, "", "m", "A100"), (2, Some(1)));
        assert!((p.hourly_cost_placed - 2.5).abs() < 1e-9);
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

    /// One GPU sample per entry: (cluster, GPU type, model or idle, tokens).
    fn fleet(gpus: &[(&str, &str, &str, f64)]) -> Vec<Sample> {
        gpus.iter()
            .enumerate()
            .map(|(i, (cluster, t, model, tokens))| {
                sample(&format!("{cluster}/n/{i}"), t, model, *tokens)
            })
            .collect()
    }

    fn priced(prices: &[(&str, f64)]) -> BTreeMap<String, f64> {
        prices.iter().map(|(t, p)| ((*t).to_owned(), *p)).collect()
    }

    #[test]
    fn the_same_model_in_many_clusters_still_gets_an_answer_no_dearer_than_greedy() {
        // Equal choices are what the search wanders among: twelve models, each on
        // both types in all three clusters, at about 60% of what they hold.
        let (mut gpus, mut curves) = (Vec::new(), Vec::new());
        let names: Vec<String> = (0..12).map(|m| format!("m{m}")).collect();
        for (m, name) in names.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let (big, small) = (190.0 + 17.0 * m as f64, 90.0 + 11.0 * m as f64);
            curves.push(curve(name, "Big", big));
            curves.push(curve(name, "Small", small));
            for cluster in ["a", "b", "c"] {
                gpus.push((cluster, "Big", name.as_str(), big * 0.6 * 300.0));
                gpus.push((cluster, "Small", name.as_str(), small * 0.6 * 300.0));
            }
        }
        let s = fleet(&gpus);
        let prices = priced(&[("Big", 1.0), ("Small", 0.6)]);
        let greedy = solve(&s, &curves, &prices, 0.2, None, false, false);
        let p = place(&s, &curves, &prices, 0.2, None, false);
        assert_ne!(p.method, Method::Greedy);
        assert_eq!(p.method == Method::Bounded, p.gap.is_some());
        assert!(p.gap.is_none_or(|g| (0.0..1.0).contains(&g)));
        assert!(p.hourly_cost_placed <= greedy.hourly_cost_placed + 1e-9);
        assert!(p.unplaced.is_empty());
    }

    #[test]
    fn beats_greedy_when_rounding_up_the_cheapest_type_wastes_money() {
        // 300 tokens/s. Big: 200/s at 1.0. Small: 100/s at 0.6, dearer per token.
        // Greedy takes two Big (2.0); one of each serves it for 1.6.
        let s = fleet(&[
            ("c", "Big", "m", 90_000.0),
            ("c", "Big", "", 0.0),
            ("c", "Small", "m", 0.0),
        ]);
        let curves = [curve("m", "Big", 200.0), curve("m", "Small", 100.0)];
        let prices = priced(&[("Big", 1.0), ("Small", 0.6)]);
        let greedy = solve(&s, &curves, &prices, 0.0, None, false, false);
        assert_eq!(greedy.method, Method::Greedy);
        assert!((greedy.hourly_cost_placed - 2.0).abs() < 1e-9);
        let p = place(&s, &curves, &prices, 0.0, None, false);
        assert_eq!(p.method, Method::Exact);
        assert_eq!(to(&p, "c", "m", "Big").1, Some(1));
        assert_eq!(to(&p, "c", "m", "Small").1, Some(1));
        assert!((p.hourly_cost_placed - 1.6).abs() < 1e-9);
        assert!(p.unplaced.is_empty());
        assert_eq!(p.weights["m"]["c"], 100);
    }

    #[test]
    fn among_equal_optima_the_replica_already_running_stays() {
        // As above, with a Small in each of two clusters. Greedy costs more, and
        // the optimum must use whichever Small is already running.
        let curves = [curve("m", "Big", 200.0), curve("m", "Small", 100.0)];
        let prices = priced(&[("Big", 1.0), ("Small", 0.6)]);
        for (running, idle) in [("a", "w"), ("w", "a")] {
            let mut s = fleet(&[
                (running, "Big", "m", 90_000.0),
                (running, "Big", "", 0.0),
                (running, "Small", "m", 0.0),
                (idle, "Small", "m", 0.0),
                (idle, "Small", "", 0.0),
            ]);
            // The idle cluster ran its slot once and holds nothing on it now.
            s[3].ts = -STEP_SECS;
            let p = place(&s, &curves, &prices, 0.0, None, false);
            assert_eq!(to(&p, running, "m", "Small"), (1, Some(1)));
            assert_eq!(to(&p, idle, "m", "Small"), (0, Some(0)));
            assert!((p.hourly_cost_placed - 1.6).abs() < 1e-9);
        }
    }

    #[test]
    fn falls_back_to_greedy_and_reports_the_shortfall_when_infeasible() {
        type Gpus<'a> = &'a [(&'a str, &'a str, &'a str, f64)];
        let two_clusters: Gpus = &[
            ("east", "A", "m", 60_000.0),
            ("east", "A", "m", 30_000.0),
            ("east", "A", "", 0.0),
            ("west", "A", "m", 0.0),
        ];
        let one_cluster: Gpus = &[("east", "A", "m", 30_000.0), ("east", "A", "", 0.0)];
        let too_few: Gpus = &[("east", "A", "m", 150_000.0)];
        // (GPUs, headroom, cover, unplaced, uncovered), one model at 100/s a GPU.
        for (gpus, headroom, cover, unplaced, uncovered) in [
            // West is too small to carry 300 alone.
            (two_clusters, 0.0, true, None, Some(200.0)),
            (one_cluster, 0.0, true, None, Some(100.0)),
            (too_few, 0.2, false, Some(500.0), None),
        ] {
            let p = place(
                &fleet(gpus),
                &[curve("m", "A", 100.0)],
                &BTreeMap::new(),
                headroom,
                None,
                cover,
            );
            assert_eq!(p.method, Method::Greedy);
            for (got, want) in [(&p.unplaced, unplaced), (&p.uncovered, uncovered)] {
                assert_eq!(got.contains_key("m"), want.is_some(), "{got:?}");
                assert!((got.get("m").unwrap_or(&0.0) - want.unwrap_or(0.0)).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn odd_input_does_not_panic() {
        let curves = [curve("m", "A", 100.0)];
        let s = fleet(&[("c", "A", "m", 15_000.0), ("c", "A", "", 0.0)]);
        for price in [f64::NAN, f64::INFINITY, -1.0] {
            let p = place(&s, &curves, &priced(&[("A", price)]), 0.0, None, false);
            assert_eq!(p.method, Method::Greedy);
            assert_eq!(to(&p, "c", "m", "A").1, Some(1));
        }
        // A free GPU type is not handed out beyond the demand.
        let p = place(&s, &curves, &priced(&[("A", 0.0)]), 0.0, None, false);
        assert_eq!(to(&p, "c", "m", "A").1, Some(1));
        // No demand, and no samples at all.
        let idle = fleet(&[("c", "A", "m", 0.0)]);
        let p = place(&idle, &curves, &BTreeMap::new(), 0.2, None, true);
        assert_eq!(to(&p, "c", "m", "A").1, Some(0));
        let p = place(&[], &curves, &BTreeMap::new(), 0.2, None, true);
        assert!(p.clusters.is_empty() && p.hourly_cost_placed.abs() < 1e-9);
    }

    #[test]
    fn matches_brute_force_and_never_costs_more_than_greedy() {
        // Two models, two clusters, two GPU types.
        const SLOTS: [(&str, &str, &str); 8] = [
            ("e", "A", "m"),
            ("e", "B", "m"),
            ("w", "A", "m"),
            ("w", "B", "m"),
            ("e", "A", "k"),
            ("e", "B", "k"),
            ("w", "A", "k"),
            ("w", "B", "k"),
        ];
        let (mut solved, mut cheaper) = (0, 0);
        for seed in 1..=60_u64 {
            let mut state = seed;
            // A 64-bit LCG; the high bits are the random ones.
            let mut next = |n: u64| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                u32::try_from((state >> 33) % n).unwrap()
            };
            let cap: [[f64; 2]; 2] =
                std::array::from_fn(|_| std::array::from_fn(|_| f64::from(50 + next(200))));
            let price: [f64; 2] = std::array::from_fn(|_| f64::from(1 + next(30)) / 10.0);
            let demand: [f64; 2] = std::array::from_fn(|_| f64::from(20 + next(250)));
            let cover = seed % 2 == 0;
            // Every slot holds one GPU, and each of the four sites has one idle.
            let mut gpus: Vec<(&str, &str, &str, f64)> = SLOTS
                .iter()
                .map(|(c, t, m)| {
                    let d = demand[usize::from(*m == "k")];
                    (*c, *t, *m, d * STEP_SECS as f64 / 4.0)
                })
                .collect();
            gpus.extend(SLOTS[..4].iter().map(|(c, t, _)| (*c, *t, "", 0.0)));
            let s = fleet(&gpus);
            let curves = [
                curve("m", "A", cap[0][0]),
                curve("m", "B", cap[0][1]),
                curve("k", "A", cap[1][0]),
                curve("k", "B", cap[1][1]),
            ];
            let prices = priced(&[("A", price[0]), ("B", price[1])]);
            // Each site has 3 GPUs: every count 0..=3 per slot.
            let mut best: Option<f64> = None;
            for code in 0..4_u32.pow(8) {
                let n: [u32; 8] = std::array::from_fn(|i| (code >> (2 * i)) & 3);
                if (0..4).any(|i| n[i] + n[i + 4] > 3) {
                    continue;
                }
                let feasible = (0..2).all(|m| {
                    let at = |i: usize| f64::from(n[4 * m + i]) * cap[m][i % 2];
                    let (east, west) = (at(0) + at(1), at(2) + at(3));
                    east + west >= demand[m] && (!cover || east.min(west) >= demand[m])
                });
                if feasible {
                    let cost = (0..8).map(|i| f64::from(n[i]) * price[i % 2]).sum();
                    best = Some(best.map_or(cost, |b: f64| b.min(cost)));
                }
            }
            let p = place(&s, &curves, &prices, 0.0, None, cover);
            let g = solve(&s, &curves, &prices, 0.0, None, cover, false);
            let Some(best) = best else {
                assert_eq!(p.method, Method::Greedy, "seed {seed}");
                continue;
            };
            solved += 1;
            assert_eq!(p.method, Method::Exact, "seed {seed}");
            assert!(p.unplaced.is_empty() && p.uncovered.is_empty());
            let cost = p.hourly_cost_placed;
            assert!(
                (cost - best).abs() < 1e-6,
                "seed {seed}: {cost} against {best}"
            );
            if g.unplaced.is_empty() && g.uncovered.is_empty() {
                assert!(cost <= g.hourly_cost_placed + 1e-9, "seed {seed}");
                cheaper += u32::from(cost < g.hourly_cost_placed - 1e-9);
            }
        }
        // The cases must exercise both solvable fleets and greedy misses.
        assert!(
            solved >= 20 && cheaper > 0,
            "{solved} solved, {cheaper} cheaper"
        );
    }
}
