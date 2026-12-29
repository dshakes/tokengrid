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
                pods: vec![],
                proposed: Some(proposed),
                peak_tokens_per_sec: 0.0,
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
