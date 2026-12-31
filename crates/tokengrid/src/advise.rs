//! Stage 2: propose replica counts from observed demand and measured capacity.
//!
//! Read-only. The output is a diff for a person to review; nothing is applied.
//! A group with no capacity curve is reported as unmeasured and left alone:
//! the measured model is the only input to a decision.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use crate::curve::Curve;
use crate::forecast::Forecast;
use crate::{STEP_SECS, Sample};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// No demand in the window: candidate for sleep.
    Sleep,
    ScaleDown,
    Keep,
    ScaleUp,
    /// Asleep, and demand is expected: start it before the demand arrives.
    Wake,
    /// No capacity curve for this model on this GPU type.
    Unmeasured,
    /// The curve never met the latency target on this GPU type.
    CannotMeetTarget,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Change {
    pub model: String,
    pub gpu_type: String,
    pub action: Action,
    /// Replicas running at the latest observed step.
    pub current: usize,
    /// GPUs one replica holds. Found on real GPUs: a replica spanning two was counted as two.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub gpus_per_replica: usize,
    /// Pods holding those GPUs, or the last ones that did when the model is
    /// asleep; stage 3 resolves the workload from these.
    pub pods: Vec<String>,
    /// Replicas needed for peak demand plus headroom. `None` when not computable.
    pub proposed: Option<usize>,
    /// Peak output tokens per second over any five-minute step.
    pub peak_tokens_per_sec: f64,
    /// Tokens per second expected over the forecast horizon; sizing uses this when
    /// present, plus `learned_margin_tokens_per_sec`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forecast_tokens_per_sec: Option<f64>,
    /// The same without the latest step's own demand: what is still to come. Decides
    /// whether a model that is asleep is woken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ahead_tokens_per_sec: Option<f64>,
    /// The season found in this model's history; absent when given by flag or
    /// none was found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub learned_season_secs: Option<i64>,
    /// Added to the forecast when sizing, in place of the headroom: what covers
    /// the chosen share of this model's past under-forecasts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub learned_margin_tokens_per_sec: Option<f64>,
    /// Measured output tokens per second per replica at the latency target.
    pub capacity_tokens_per_sec: Option<f64>,
}

fn one() -> usize {
    1
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_one(n: &usize) -> bool {
    *n == 1
}

/// A step, the pods seen at it and the GPUs they held.
type Seen<'a> = (i64, BTreeSet<&'a str>, BTreeSet<&'a str>);

#[derive(Debug, Serialize, Deserialize)]
pub struct Advice {
    pub headroom: f64,
    pub changes: Vec<Change>,
    /// Net GPUs the proposal frees (negative: it needs more).
    pub gpus_freed: i64,
    /// Every GPU seen at the latest step, by type, held or not.
    #[serde(default)]
    pub gpus: BTreeMap<String, usize>,
}

/// ponytail: sizes each (model, GPU type) group on its own and assumes one GPU
/// per replica. Moving a model between GPU types needs the stage 3 solver.
#[must_use]
pub fn advise(samples: &[Sample], curves: &[Curve], headroom: f64) -> Advice {
    advise_with(samples, curves, headroom, None)
}

/// As [`advise`], sizing on the forecast for the next horizon instead of the
/// window's peak. A model with nothing expected is a sleep candidate; a model
/// that is asleep with demand expected is woken, to one replica when unmeasured.
/// A learned margin is added to the forecast and `headroom` stays as the floor under
/// it, so learning can add room but never take away what the operator asked for; it
/// never turns an empty forecast into demand.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn advise_with(
    samples: &[Sample],
    curves: &[Curve],
    headroom: f64,
    forecast: Option<Forecast>,
) -> Advice {
    let latest = samples.iter().map(|s| s.ts).max().unwrap_or(0);
    let first = samples.iter().map(|s| s.ts).min().unwrap_or(0);
    // The pods of the last step a model was seen at, and the GPUs they held then.
    let mut last_pods: BTreeMap<(&str, &str), Seen> = BTreeMap::new();
    let mut tokens: BTreeMap<(&str, &str), HashMap<i64, f64>> = BTreeMap::new();
    let mut pods_now: BTreeMap<(&str, &str), BTreeSet<&str>> = BTreeMap::new();
    for s in samples.iter().filter(|s| !s.model.is_empty()) {
        let key = (s.model.as_str(), s.gpu_type.as_str());
        *tokens.entry(key).or_default().entry(s.ts).or_default() += s.tokens;
        if s.ts == latest {
            pods_now.entry(key).or_default().insert(s.pod.as_str());
        }
        let last = last_pods.entry(key).or_default();
        if s.ts > last.0 {
            *last = (s.ts, BTreeSet::new(), BTreeSet::new());
        }
        if s.ts == last.0 {
            last.1.insert(s.pod.as_str());
            last.2.insert(s.gpu.as_str());
        }
    }
    let capacity: HashMap<(&str, &str), Option<f64>> = curves
        .iter()
        .map(|c| {
            (
                (c.model.as_str(), c.gpu_type.as_str()),
                c.capacity_tokens_per_sec,
            )
        })
        .collect();

    let mut changes = Vec::new();
    let mut freed = 0_i64;
    for (key, by_step) in &tokens {
        let current = pods_now.get(key).map_or(0, BTreeSet::len);
        let per = last_pods
            .get(key)
            .map_or(1, |p| p.2.len().div_ceil(p.1.len().max(1)).max(1));
        let peak = by_step.values().copied().fold(0.0, f64::max) / STEP_SECS as f64;
        let cap = capacity.get(key).copied();
        #[allow(clippy::cast_precision_loss)]
        let learned = forecast.map(|f| (f, f.learn(by_step, first, latest)));
        let project = |floor| {
            let (f, l) = learned?;
            f.project(by_step, first, latest, l.season_secs?, floor)
                .map(|p| p / STEP_SECS as f64)
        };
        let expected = project(true);
        let demand = expected.unwrap_or(peak);
        let margin = learned
            .and_then(|(_, l)| l.margin)
            .map(|m| m / STEP_SECS as f64);
        let sized = match margin {
            Some(m) => (demand + m).max(demand * (1.0 + headroom)),
            None => demand * (1.0 + headroom),
        };
        let (action, proposed) = match cap {
            _ if demand <= 0.0 => (Action::Sleep, Some(0)),
            None | Some(None) if current == 0 => (Action::Wake, Some(1)),
            None => (Action::Unmeasured, None),
            Some(None) => (Action::CannotMeetTarget, None),
            Some(Some(c)) if c <= 0.0 => (Action::CannotMeetTarget, None),
            Some(Some(c)) => {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let need = ((sized / c).ceil() as usize).max(1);
                let action = match need.cmp(&current) {
                    _ if current == 0 => Action::Wake,
                    std::cmp::Ordering::Less => Action::ScaleDown,
                    std::cmp::Ordering::Equal => Action::Keep,
                    std::cmp::Ordering::Greater => Action::ScaleUp,
                };
                (action, Some(need))
            }
        };
        if let Some(p) = proposed {
            let n = |v: usize| i64::try_from(v).unwrap_or(i64::MAX);
            freed += (n(current) - n(p)).saturating_mul(n(per));
        }
        changes.push(Change {
            model: key.0.to_owned(),
            gpu_type: key.1.to_owned(),
            action,
            current,
            gpus_per_replica: per,
            pods: last_pods
                .get(key)
                .into_iter()
                .flat_map(|(_, pods, _)| pods)
                .map(|p| (*p).to_owned())
                .collect(),
            proposed,
            peak_tokens_per_sec: peak,
            forecast_tokens_per_sec: expected,
            ahead_tokens_per_sec: project(false),
            learned_season_secs: learned.and_then(|(_, l)| l.season_secs.filter(|_| l.detected)),
            learned_margin_tokens_per_sec: margin,
            capacity_tokens_per_sec: cap.flatten(),
        });
    }
    let mut all: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for s in samples.iter().filter(|s| s.ts == latest) {
        all.entry(s.gpu_type.clone()).or_default().insert(&s.gpu);
    }
    Advice {
        headroom,
        changes,
        gpus_freed: freed,
        gpus: all.into_iter().map(|(k, v)| (k, v.len())).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ts: i64, gpu: &str, model: &str, tokens: f64) -> Sample {
        Sample {
            ts,
            gpu: gpu.to_owned(),
            gpu_type: "A100".to_owned(),
            pod: format!("{model}-{gpu}"),
            model: model.to_owned(),
            tokens,
            ttft_ok: None,
        }
    }

    fn curve(model: &str, cap: Option<f64>) -> Curve {
        Curve {
            model: model.to_owned(),
            gpu_type: "A100".to_owned(),
            ttft_target: 1.0,
            points: vec![],
            capacity_rps: cap.map(|c| c / 100.0),
            capacity_tokens_per_sec: cap,
            lower_bound: false,
        }
    }

    fn find<'a>(a: &'a Advice, model: &str) -> &'a Change {
        a.changes.iter().find(|c| c.model == model).unwrap()
    }

    #[test]
    fn sizes_to_peak_plus_headroom() {
        // Three GPUs; peak step carries 60,000 tokens = 200 tokens/s. With 20%
        // headroom that is 240 tokens/s; at 150 per GPU, two GPUs are enough.
        let mut s = Vec::new();
        for g in ["g0", "g1", "g2"] {
            s.push(sample(0, g, "hot", 10_000.0));
            s.push(sample(300, g, "hot", 20_000.0));
        }
        let a = advise(&s, &[curve("hot", Some(150.0))], 0.2);
        let c = find(&a, "hot");
        assert_eq!(
            (c.current, c.proposed, &c.action),
            (3, Some(2), &Action::ScaleDown)
        );
        assert_eq!(a.gpus_freed, 1);
    }

    #[test]
    fn no_demand_is_a_sleep_candidate_even_without_a_curve() {
        let s = vec![sample(0, "g0", "tail", 0.0), sample(300, "g0", "tail", 0.0)];
        let a = advise(&s, &[], 0.2);
        assert_eq!(find(&a, "tail").action, Action::Sleep);
        assert_eq!(a.gpus_freed, 1);
    }

    #[test]
    fn demand_without_a_curve_is_left_alone() {
        let a = advise(&[sample(0, "g0", "m", 5_000.0)], &[], 0.2);
        let c = find(&a, "m");
        assert_eq!((&c.action, c.proposed), (&Action::Unmeasured, None));
        assert_eq!(a.gpus_freed, 0);
    }

    #[test]
    fn a_curve_that_never_met_the_target_blocks_the_proposal() {
        let a = advise(&[sample(0, "g0", "m", 5_000.0)], &[curve("m", None)], 0.2);
        assert_eq!(find(&a, "m").action, Action::CannotMeetTarget);
    }

    #[test]
    fn scales_up_when_peak_exceeds_capacity() {
        // 90,000 tokens in a step = 300 tokens/s on one GPU rated 150.
        let a = advise(
            &[sample(0, "g0", "m", 90_000.0)],
            &[curve("m", Some(150.0))],
            0.0,
        );
        let c = find(&a, "m");
        assert_eq!((c.proposed, &c.action), (Some(2), &Action::ScaleUp));
        assert_eq!(a.gpus_freed, -1);
    }

    #[test]
    fn a_model_with_a_burst_due_sleeps_until_just_before_it() {
        const F: Forecast = Forecast {
            horizon_secs: 600,
            season_secs: Some(3600),
            quantile: 0.95,
        };
        // One GPU, hourly burst at 600 s. No curve: the model is unmeasured.
        let run = |until: i64, asleep_from: i64| -> Vec<Sample> {
            (0..=until / 300)
                .map(|k| k * 300)
                .filter(|ts| *ts < asleep_from)
                .map(|ts| sample(ts, "g0", "tail", if ts % 3600 == 600 { 900.0 } else { 0.0 }))
                // Another model keeps the clock moving while this one is asleep.
                .chain((0..=until / 300).map(|k| sample(k * 300, "g1", "other", 1.0)))
                .collect()
        };
        // Mid-season, nothing due in ten minutes: sleep.
        let a = advise_with(&run(5400, i64::MAX), &[], 0.2, Some(F));
        assert_eq!(find(&a, "tail").action, Action::Sleep);
        // Asleep since 5700; at 3900 + 3600 - 600 the burst is due: wake to one replica.
        let a = advise_with(&run(7200, 5700), &[], 0.2, Some(F));
        let c = find(&a, "tail");
        assert_eq!(
            (&c.action, c.current, c.proposed),
            (&Action::Wake, 0, Some(1))
        );
        assert_eq!(
            c.pods,
            vec!["tail-g0"],
            "the last pods seen name the workload"
        );
    }

    #[test]
    fn a_learned_margin_is_reported_and_headroom_stays_the_floor() {
        let f = Forecast {
            horizon_secs: 600,
            season_secs: None,
            quantile: 0.95,
        };
        // 100 tokens/s every 40 minutes, always expected: nothing to add.
        let s: Vec<Sample> = (0..100)
            .map(|k| {
                let tokens = if k % 8 == 0 { 30_000.0 } else { 300.0 };
                sample(k * 300, "g0", "m", tokens)
            })
            .collect();
        let a = advise_with(&s, &[curve("m", Some(110.0))], 0.5, Some(f));
        let c = find(&a, "m");
        assert_eq!(c.learned_season_secs, Some(2400));
        assert_eq!(c.learned_margin_tokens_per_sec, Some(0.0));
        // With no headroom the exact forecast fits one GPU on the burst step.
        let due = advise_with(&s[..97], &[curve("m", Some(110.0))], 0.0, Some(f));
        assert_eq!(find(&due, "m").proposed, Some(1));
        // 50% headroom still asks for two, learned margin or not.
        let due = advise_with(&s[..97], &[curve("m", Some(110.0))], 0.5, Some(f));
        assert_eq!(find(&due, "m").proposed, Some(2));
        let fixed = Forecast { quantile: 0.0, ..f };
        let due = advise_with(&s[..97], &[curve("m", Some(110.0))], 0.5, Some(fixed));
        assert_eq!(find(&due, "m").proposed, Some(2));
    }

    #[test]
    fn a_replica_spanning_two_gpus_is_one_replica() {
        let mut s = vec![sample(0, "g0", "m", 60_000.0), sample(0, "g1", "m", 0.0)];
        s[1].pod = s[0].pod.clone();
        let a = advise(&s, &[curve("m", Some(100.0))], 0.2);
        let c = find(&a, "m");
        // 200 tokens/s plus headroom against 100 per replica: three replicas, six GPUs.
        assert_eq!((c.current, c.gpus_per_replica, c.proposed), (1, 2, Some(3)));
        assert_eq!(a.gpus_freed, -4);
    }

    #[test]
    fn unallocated_gpus_are_ignored() {
        let a = advise(&[sample(0, "g0", "", 0.0)], &[], 0.2);
        assert!(a.changes.is_empty());
    }
}
