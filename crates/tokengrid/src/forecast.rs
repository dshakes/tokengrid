//! Forecast: the demand to expect over the next horizon.
//!
//! ponytail: seasonal-naive. The highest demand seen at the same phase of any
//! earlier season in the window, never below the latest step, scaled by how the
//! last season compared with the one before. A learned model replaces this when
//! replay shows it missing; it has no way to see demand that arrived while a
//! model was asleep.

use std::collections::HashMap;

use crate::STEP_SECS;

#[derive(Debug, Clone, Copy)]
pub struct Forecast {
    /// How far ahead to cover. Should exceed the time a model takes to start.
    pub horizon_secs: i64,
    /// The period demand repeats on: a day, a week, or the lab's 20 minutes.
    pub season_secs: i64,
}

impl Forecast {
    /// Peak tokens per step expected in `(latest, latest + one step + horizon]`, from a
    /// series keyed by step start. `None` when the window holds less than one
    /// season, so there is nothing to project from.
    #[must_use]
    pub fn peak(&self, by_step: &HashMap<i64, f64>, first: i64, latest: i64) -> Option<f64> {
        self.project(by_step, first, latest, true)
    }

    /// As [`Self::peak`], without the floor of the latest step: what is still to
    /// come. For a model that is asleep the latest step can only be demand from
    /// before it slept, and waking it for that undoes the sleep.
    #[must_use]
    pub fn ahead(&self, by_step: &HashMap<i64, f64>, first: i64, latest: i64) -> Option<f64> {
        self.project(by_step, first, latest, false)
    }

    fn project(
        &self,
        by_step: &HashMap<i64, f64>,
        first: i64,
        latest: i64,
        floor: bool,
    ) -> Option<f64> {
        let season = (self.season_secs / STEP_SECS).max(1) * STEP_SECS;
        if latest - first < season {
            return None;
        }
        let at = |t: i64| by_step.get(&t).copied().unwrap_or(0.0);
        let mut peak = if floor { at(latest) } else { 0.0 };
        let mut t = latest + STEP_SECS;
        // The latest step is up to one step behind the clock, so look one step
        // further than the horizon: a burst must not fall in that gap.
        while t <= latest + STEP_SECS + self.horizon_secs.max(STEP_SECS) {
            let mut past = t - season;
            // Seasons, most recent first, in which the model was up at this point
            // and served nothing.
            let mut quiet = 0;
            while past + STEP_SECS >= first {
                // One step of slack either side: real periods drift.
                let near = [past - STEP_SECS, past, past + STEP_SECS];
                let seen: Vec<f64> = near
                    .iter()
                    .filter(|n| (first..=latest).contains(*n))
                    .filter_map(|n| by_step.get(n).copied())
                    .collect();
                peak = seen.iter().copied().fold(peak, f64::max);
                // Waking is for demand still to come. Two periods in a row awake
                // and idle here mean the pattern has ended (the traffic moved, or
                // stopped): older periods no longer argue for a wake.
                if !floor && !seen.is_empty() {
                    if seen.iter().all(|v| *v <= 0.0) {
                        quiet += 1;
                        if quiet == 2 {
                            break;
                        }
                    } else {
                        quiet = 0;
                    }
                }
                past -= season;
            }
            t += STEP_SECS;
        }
        let mean = |from: i64| {
            let steps = season / STEP_SECS;
            #[allow(clippy::cast_precision_loss)]
            let n = steps as f64;
            (0..steps).map(|k| at(from + k * STEP_SECS)).sum::<f64>() / n
        };
        let (last, before) = (
            mean(latest - season + STEP_SECS),
            mean(latest - 2 * season + STEP_SECS),
        );
        let growth = if latest - first >= 2 * season && before > 0.0 {
            (last / before).clamp(0.5, 2.0)
        } else {
            1.0
        };
        Some(peak * growth)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: Forecast = Forecast {
        horizon_secs: 600,
        season_secs: 3600,
    };

    fn series(points: &[(i64, f64)]) -> HashMap<i64, f64> {
        points.iter().copied().collect()
    }

    #[test]
    fn ahead_stops_waking_for_a_pattern_that_ended_two_periods_ago() {
        // Hourly season. Busy at the same point three and four hours ago, then
        // awake and idle there for the last two hours.
        let f = Forecast {
            horizon_secs: 300,
            season_secs: 3600,
        };
        let mut pts = vec![(300, 900.0), (3900, 900.0), (7500, 0.0), (11_100, 0.0)];
        assert_eq!(f.ahead(&series(&pts), 0, 14_400), Some(0.0));
        // Idle for one period only: still woken.
        pts[2] = (7500, 900.0);
        assert!(f.ahead(&series(&pts), 0, 14_400).is_some_and(|v| v > 0.0));
        // Asleep (no samples) rather than idle: the older periods still count.
        let asleep = [(300, 900.0), (3900, 900.0)];
        assert!(
            f.ahead(&series(&asleep), 0, 14_400)
                .is_some_and(|v| v > 0.0)
        );
    }

    #[test]
    fn ahead_ignores_a_burst_that_just_ended() {
        // A burst an hour ago and one in the latest step, on a two-hour season:
        // nothing is due inside the horizon, though the latest step is busy.
        let f = Forecast {
            horizon_secs: 300,
            season_secs: 7200,
        };
        let s = series(&[(3600, 900.0), (7200, 900.0)]);
        assert_eq!(f.peak(&s, 0, 7200), Some(900.0));
        assert_eq!(f.ahead(&s, 0, 7200), Some(0.0));
    }

    #[test]
    fn expects_the_burst_seen_at_this_phase_last_season() {
        // A burst at 600 in an hourly season; now 3900, so 4200 is one season after it.
        let s = series(&[(600, 900.0)]);
        assert_eq!(DAY.peak(&s, 0, 3900), Some(900.0));
    }

    #[test]
    fn covers_the_step_the_data_is_behind_the_clock() {
        // Burst at 600, hourly. Data to 3300 with a 300 s horizon: the clock may be
        // at 3599, and the burst due at 4200 is then inside the next ten minutes.
        let f = Forecast {
            horizon_secs: 300,
            season_secs: 3600,
        };
        assert_eq!(f.peak(&series(&[(600, 900.0)]), 0, 3600), Some(900.0));
    }

    #[test]
    fn expects_nothing_when_the_burst_is_outside_the_horizon() {
        let s = series(&[(600, 900.0)]);
        assert_eq!(DAY.peak(&s, 0, 4800), Some(0.0));
    }

    #[test]
    fn never_falls_below_the_latest_step() {
        let s = series(&[(3600, 500.0)]);
        assert_eq!(DAY.peak(&s, 0, 3600), Some(500.0));
    }

    #[test]
    fn has_no_opinion_on_less_than_one_season() {
        assert_eq!(DAY.peak(&series(&[(0, 9.0)]), 0, 1800), None);
    }

    #[test]
    fn scales_by_growth_between_the_last_two_seasons() {
        // Steady 100 per step for two seasons, then 150: growth 1.5.
        let mut pts = Vec::new();
        for k in 0..12 {
            pts.push((k * 300, 100.0));
            pts.push((3600 + k * 300, 100.0));
            pts.push((7200 + k * 300, 150.0));
        }
        let got = DAY.peak(&series(&pts), 0, 10_800 - 300).unwrap();
        assert!((got - 225.0).abs() < 1e-9, "{got}");
    }
}
