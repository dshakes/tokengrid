//! Replay recorded demand against a proposal before anyone applies it.
//!
//! Sizing and replay should use different windows: size on the recent past,
//! replay over a longer or different period. A step is "over" when its demand
//! exceeds the measured capacity of the GPUs the model would have.
//!
//! ponytail: capacity is the flat measured ceiling per GPU, with no queueing.
//! llm-d's simulator (BLIS) is the upgrade when it ships.

use std::collections::{BTreeMap, HashMap};

use serde::Serialize;

use crate::advise::Advice;
use crate::curve::Curve;
use crate::forecast::{Forecast, detect_season};
use crate::{STEP_SECS, Sample};

#[derive(Debug, Serialize, PartialEq)]
pub struct Replayed {
    pub model: String,
    pub gpu_type: String,
    /// Steps in the replay window with any data for this group.
    pub steps: usize,
    /// Steps where demand exceeded capacity with the GPUs held when the advice was written.
    pub over_now: usize,
    /// Steps where demand would exceed capacity with the proposed GPUs.
    pub over_proposed: usize,
    /// Highest demand as a share of proposed capacity. `None` when the proposal is zero GPUs.
    pub peak_load_proposed: Option<f64>,
    /// Backtest only, measured models: GPUs the policy would have held, summed
    /// over the steps. Lower is less over-provisioning.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_steps: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct Replay {
    pub groups: Vec<Replayed>,
    /// Groups the proposal makes worse on this window. A gate: zero to proceed.
    pub regressions: usize,
}

#[must_use]
pub fn replay(samples: &[Sample], advice: &Advice) -> Replay {
    let mut demand: BTreeMap<(&str, &str), HashMap<i64, f64>> = BTreeMap::new();
    for s in samples.iter().filter(|s| !s.model.is_empty()) {
        *demand
            .entry((&s.model, &s.gpu_type))
            .or_default()
            .entry(s.ts)
            .or_default() += s.tokens;
    }
    let mut groups = Vec::new();
    for c in &advice.changes {
        let (Some(cap), Some(proposed)) = (c.capacity_tokens_per_sec, c.proposed) else {
            continue;
        };
        let Some(steps) = demand.get(&(c.model.as_str(), c.gpu_type.as_str())) else {
            continue;
        };
        #[allow(clippy::cast_precision_loss)]
        let (held_cap, next_cap) = (c.current as f64 * cap, proposed as f64 * cap);
        let rates: Vec<f64> = steps.values().map(|t| t / STEP_SECS as f64).collect();
        groups.push(Replayed {
            model: c.model.clone(),
            gpu_type: c.gpu_type.clone(),
            steps: rates.len(),
            over_now: rates.iter().filter(|r| **r > held_cap).count(),
            over_proposed: rates.iter().filter(|r| **r > next_cap).count(),
            peak_load_proposed: (next_cap > 0.0)
                .then(|| rates.iter().fold(0.0, |m, r| f64::max(m, r / next_cap))),
            gpu_steps: None,
        });
    }
    let regressions = groups
        .iter()
        .filter(|g| g.over_proposed > g.over_now)
        .count();
    Replay {
        groups,
        regressions,
    }
}

/// How often a backtest relearns season and margin.
/// ponytail: hourly, though the controller relearns every cycle; every step is
/// twelve times the work.
const RELEARN_STEPS: usize = 12;

/// Backtest sizing on a forecast, the way the controller would have run it: at
/// each past step, size the group on what the forecast said then, or on the peak
/// so far when it said nothing, and count the steps where the demand that
/// followed was more than that. Season and margin are learned only from what was
/// known then. Counting starts after one season. A model with no curve is only
/// judged on sleep: demand that arrived while it would have been asleep.
/// `over_now` uses the GPUs held at the latest step.
#[must_use]
pub fn backtest(samples: &[Sample], curves: &[Curve], headroom: f64, forecast: Forecast) -> Replay {
    walk(samples, curves, headroom, forecast, forecast)
}

/// [`backtest`] of `forecast` and of `baseline` over the same steps.
#[must_use]
pub fn compare(
    samples: &[Sample],
    curves: &[Curve],
    headroom: f64,
    forecast: Forecast,
    baseline: Forecast,
) -> (Replay, Replay) {
    (
        backtest(samples, curves, headroom, forecast),
        walk(samples, curves, headroom, baseline, forecast),
    )
}

/// `warmup` decides which steps are counted, `forecast` how they are sized.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn walk(
    samples: &[Sample],
    curves: &[Curve],
    headroom: f64,
    forecast: Forecast,
    warmup: Forecast,
) -> Replay {
    let latest = samples.iter().map(|s| s.ts).max().unwrap_or(0);
    let first = samples.iter().map(|s| s.ts).min().unwrap_or(0);
    let mut demand: BTreeMap<(&str, &str), HashMap<i64, f64>> = BTreeMap::new();
    let mut held: HashMap<(&str, &str), usize> = HashMap::new();
    for s in samples.iter().filter(|s| !s.model.is_empty()) {
        let key = (s.model.as_str(), s.gpu_type.as_str());
        *demand.entry(key).or_default().entry(s.ts).or_default() += s.tokens;
        if s.ts == latest {
            *held.entry(key).or_default() += 1;
        }
    }
    let mut groups = Vec::new();
    for (key, series) in &demand {
        let cap = curves
            .iter()
            .find(|c| c.model == key.0 && c.gpu_type == key.1)
            .and_then(|c| c.capacity_tokens_per_sec)
            .filter(|c| *c > 0.0);
        let now = held.get(key).copied().unwrap_or(0) as f64;
        let (mut steps, mut over_now, mut over_proposed) = (0, 0, 0);
        let mut gpu_steps = 0_u64;
        // With no season at all, the first half of the window, a day at most.
        let start = first
            + warmup
                .season_secs
                .or_else(|| detect_season(series, first, latest))
                .unwrap_or_else(|| ((latest - first) / 2).min(86_400));
        let mut learned = None;
        let mut seen = 0.0_f64;
        let mut t = first;
        while t < latest {
            seen = seen.max(series.get(&t).copied().unwrap_or(0.0));
            let at = t;
            t += STEP_SECS;
            if at < start {
                continue;
            }
            if steps % RELEARN_STEPS == 0 {
                learned = Some(forecast.learn(series, first, at));
            }
            let Some(l) = learned else { continue };
            let next = series.get(&t).copied().unwrap_or(0.0) / STEP_SECS as f64;
            let expected = l
                .season_secs
                .and_then(|s| forecast.project(series, first, at, s, true));
            // A margin belongs to a forecast; the peak so far keeps the headroom.
            let margin = l.margin.filter(|_| expected.is_some());
            let expected = expected.unwrap_or(seen) / STEP_SECS as f64;
            let sized = match margin {
                Some(m) => (expected + m / STEP_SECS as f64).max(expected * (1.0 + headroom)),
                None => expected * (1.0 + headroom),
            };
            let gpus = cap.map(|c| (sized / c).ceil().max(1.0));
            let room = match (gpus, cap) {
                _ if expected <= 0.0 => 0.0,
                (Some(g), Some(c)) => {
                    gpu_steps += g as u64;
                    g * c
                }
                _ => f64::INFINITY,
            };
            steps += 1;
            over_proposed += usize::from(next > room);
            over_now += usize::from(cap.is_some_and(|c| next > now * c));
        }
        groups.push(Replayed {
            model: key.0.to_owned(),
            gpu_type: key.1.to_owned(),
            steps,
            over_now,
            over_proposed,
            peak_load_proposed: None,
            gpu_steps: cap.map(|_| gpu_steps),
        });
    }
    let regressions = groups
        .iter()
        .filter(|g| g.over_proposed > g.over_now)
        .count();
    Replay {
        groups,
        regressions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::advise::{Action, Change};

    #[test]
    fn backtest_passes_a_regular_burst_and_flags_one_the_forecast_could_not_see() {
        let f = Forecast {
            horizon_secs: 600,
            season_secs: Some(3600),
            quantile: 0.95,
        };
        let fleet = |bursts: &[i64]| -> Vec<Sample> {
            (0..=48)
                .map(|k| k * 300)
                .map(|ts| s(ts, if bursts.contains(&ts) { 50.0 } else { 0.0 }))
                .collect()
        };
        // Hourly at the same phase: every burst after the first season was expected.
        let regular = backtest(&fleet(&[600, 4200, 7800, 11_400]), &[], 0.2, f);
        assert_eq!(
            (regular.regressions, regular.groups[0].over_proposed),
            (0, 0)
        );
        // One burst off the pattern arrives while the model would have been asleep.
        let surprise = backtest(&fleet(&[600, 4200, 9900]), &[], 0.2, f);
        assert_eq!(
            (surprise.regressions, surprise.groups[0].over_proposed),
            (1, 1)
        );
    }

    #[test]
    fn a_learned_backtest_misses_less_than_a_daily_season_on_a_forty_minute_pattern() {
        let learned = Forecast {
            horizon_secs: 300,
            season_secs: None,
            quantile: 0.95,
        };
        let daily = Forecast {
            season_secs: Some(86_400),
            quantile: 0.0,
            ..learned
        };
        let window: Vec<Sample> = (0..200)
            .map(|k| s(k * 300, if k % 8 == 0 { 50.0 } else { 0.0 }))
            .collect();
        let curve = Curve {
            model: "m".into(),
            gpu_type: "A100".into(),
            ttft_target: 1.0,
            points: vec![],
            capacity_rps: None,
            capacity_tokens_per_sec: Some(100.0),
            lower_bound: false,
        };
        let (new, old) = compare(&window, &[curve], 0.2, learned, daily);
        let (new, old) = (&new.groups[0], &old.groups[0]);
        assert_eq!((new.steps, new.over_proposed), (old.steps, 0));
        // Under a day of history the daily season is the peak so far: never asleep.
        assert!(new.gpu_steps < old.gpu_steps, "{new:?} {old:?}");
    }

    #[test]
    fn a_model_with_no_season_is_still_backtested() {
        let window: Vec<Sample> = (0..100).map(|k| s(k * 300, 50.0)).collect();
        let f = Forecast {
            horizon_secs: 300,
            season_secs: None,
            quantile: 0.95,
        };
        let r = backtest(&window, &[], 0.2, f);
        assert!(r.groups[0].steps > 0);
        assert_eq!(r.groups[0].over_proposed, 0);
    }

    fn s(ts: i64, tokens_per_sec: f64) -> Sample {
        Sample {
            ts,
            gpu: "g".into(),
            gpu_type: "A100".into(),
            pod: "p".into(),
            model: "m".into(),
            tokens: tokens_per_sec * STEP_SECS as f64,
            ttft_ok: None,
        }
    }
    fn advice(current: usize, proposed: usize) -> Advice {
        Advice {
            headroom: 0.2,
            gpus_freed: 0,
            gpus: BTreeMap::new(),
            changes: vec![Change {
                model: "m".into(),
                gpu_type: "A100".into(),
                action: Action::ScaleDown,
                current,
                gpus_per_replica: 1,
                pods: vec![],
                proposed: Some(proposed),
                peak_tokens_per_sec: 0.0,
                forecast_tokens_per_sec: None,
                ahead_tokens_per_sec: None,
                learned_season_secs: None,
                learned_margin_tokens_per_sec: None,
                capacity_tokens_per_sec: Some(100.0),
            }],
        }
    }

    #[test]
    fn a_proposal_sized_on_a_quiet_hour_fails_replay_over_a_busy_one() {
        let window = [s(0, 50.0), s(300, 90.0), s(600, 250.0)];
        let r = replay(&window, &advice(3, 1));
        assert_eq!(
            (
                r.groups[0].over_now,
                r.groups[0].over_proposed,
                r.regressions
            ),
            (0, 1, 1)
        );
        assert_eq!(r.groups[0].peak_load_proposed, Some(2.5));
    }

    #[test]
    fn a_proposal_that_covers_the_window_passes() {
        let r = replay(&[s(0, 50.0), s(300, 190.0)], &advice(3, 2));
        assert_eq!((r.groups[0].over_proposed, r.regressions), (0, 0));
    }

    #[test]
    fn sleeping_a_model_that_had_traffic_is_a_regression() {
        let r = replay(&[s(0, 1.0)], &advice(1, 0));
        assert_eq!((r.regressions, r.groups[0].peak_load_proposed), (1, None));
    }
}
