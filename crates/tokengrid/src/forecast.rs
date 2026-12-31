//! Forecast: the demand to expect over the next horizon.
//!
//! ponytail: seasonal-naive. The highest demand seen at the same phase of any
//! earlier season in the window, never below the latest step, scaled by how the
//! last season compared with the one before. The season is learned from each
//! model's own history unless given, and so is the margin for under-forecasts.
//! It has no way to see demand that arrived while a model was asleep.

use std::collections::HashMap;

use crate::STEP_SECS;

/// Shortest and longest season searched step by step: 20 minutes and (about) a day,
/// in steps.
const SHORTEST: usize = 4;
const DAY: usize = 288;
/// The one longer season searched.
const WEEK: usize = 7 * DAY;
/// Most recent history searched for a season: four weeks.
const HISTORY: usize = 4 * WEEK;
/// Autocorrelation a season must reach; more on a short history, where noise does.
const THRESHOLD: f64 = 0.3;
/// Most recent rolling origins the margin is calibrated on: two days.
const CALIBRATION: i64 = 576;

#[derive(Debug, Clone, Copy)]
pub struct Forecast {
    /// How far ahead to cover. Should exceed the time a model takes to start.
    pub horizon_secs: i64,
    /// The period demand repeats on. `None` learns it from the history.
    pub season_secs: Option<i64>,
    /// Share of past under-forecasts the learned margin covers, in `(0, 1)`.
    /// Anything else learns no margin.
    pub quantile: f64,
}

/// What one model's history says.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Learned {
    /// The season in use, given or detected. `None`: no season, so no forecast
    /// and the caller sizes on the window's peak.
    pub season_secs: Option<i64>,
    /// The season was found in the history rather than given.
    pub detected: bool,
    /// Tokens per step to add to the forecast when sizing. `None`: too little
    /// history to calibrate, so the fixed headroom applies.
    pub margin: Option<f64>,
}

/// Demand in one step; a missing or non-finite sample counts as none.
fn at(by_step: &HashMap<i64, f64>, t: i64) -> f64 {
    by_step
        .get(&t)
        .copied()
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

/// The period with the strongest autocorrelation among 20 minutes to a day, and
/// a week, that the history holds at least twice. A candidate must be a local
/// maximum reached after a trough, so that a smooth series does not pass for a
/// very short season. The shortest candidate close to the best wins, so that a
/// multiple of the period does not.
pub(crate) fn detect_season(by_step: &HashMap<i64, f64>, first: i64, latest: i64) -> Option<i64> {
    let n = usize::try_from(latest.saturating_sub(first) / STEP_SECS)
        .ok()?
        .saturating_add(1)
        .min(HISTORY);
    if n < 2 * SHORTEST {
        return None;
    }
    let mut x: Vec<f64> = (0..n)
        .rev()
        .map(|k| at(by_step, latest - i64::try_from(k).unwrap_or(0) * STEP_SECS))
        .collect();
    let mean = x.iter().sum::<f64>() / n as f64;
    for v in &mut x {
        *v -= mean;
    }
    let variance: f64 = x.iter().map(|v| v * v).sum();
    if !(variance.is_finite() && variance > 0.0) {
        return None;
    }
    let r = |lag: usize| {
        let sum: f64 = x[lag..].iter().zip(&x).map(|(a, b)| a * b).sum();
        sum / variance * n as f64 / (n - lag) as f64
    };
    let threshold = THRESHOLD.max(4.0 / (n as f64).sqrt());
    // A little past a day, so that a daily peak that noise moved by a step is found.
    let longest = (n / 2).min(DAY + 6);
    let acf: Vec<f64> = (0..=longest + 1).map(r).collect();
    let mut found = Vec::new();
    let mut trough = f64::INFINITY;
    let mut consider = |lag: usize, here: f64, before: f64, after: f64, trough: f64| {
        if here >= threshold && here >= before && here >= after && trough < here / 2.0 {
            found.push((lag, here));
        }
    };
    for lag in 1..=longest {
        if lag >= SHORTEST {
            consider(lag, acf[lag], acf[lag - 1], acf[lag + 1], trough);
        }
        trough = trough.min(acf[lag]);
    }
    if n >= 2 * WEEK {
        consider(WEEK, r(WEEK), r(WEEK - 1), r(WEEK + 1), trough);
    }
    let best = found.iter().map(|c| c.1).fold(0.0, f64::max);
    let (lag, _) = found.into_iter().find(|c| c.1 >= 0.9 * best)?;
    Some(i64::try_from(lag).ok()? * STEP_SECS)
}

impl Forecast {
    /// The season and margin for one model, from a series keyed by step start.
    #[must_use]
    pub fn learn(&self, by_step: &HashMap<i64, f64>, first: i64, latest: i64) -> Learned {
        let season_secs = self
            .season_secs
            .or_else(|| detect_season(by_step, first, latest));
        Learned {
            season_secs,
            detected: self.season_secs.is_none() && season_secs.is_some(),
            margin: season_secs.and_then(|s| self.margin(by_step, first, latest, s)),
        }
    }

    /// Split conformal prediction: run the forecaster at earlier origins, using
    /// only what was known at each, and take the `quantile` of how far the
    /// demand that followed exceeded it, as the `ceil((n + 1) * quantile)`-th
    /// smallest of `n`. Coverage holds as far as those errors are exchangeable
    /// with the next one, which demand over time only approximates, and the
    /// season was picked on the same history. `None` when `n` is too small for
    /// the quantile.
    fn margin(
        &self,
        by_step: &HashMap<i64, f64>,
        first: i64,
        latest: i64,
        season_secs: i64,
    ) -> Option<f64> {
        if !(self.quantile > 0.0 && self.quantile < 1.0) {
            return None;
        }
        // The steps `project` covers, counted from its origin.
        let reach = 1 + self.horizon_secs.max(STEP_SECS) / STEP_SECS;
        let newest = latest - reach * STEP_SECS;
        let mut under: Vec<f64> = (0..CALIBRATION)
            .map(|k| newest - k * STEP_SECS)
            .take_while(|t| *t >= first)
            .filter_map(|t| {
                let expected = self.project(by_step, first, t, season_secs, true)?;
                // No sample at all: the model was not up, so nothing was learned.
                let actual = (1..=reach)
                    .filter_map(|k| by_step.get(&(t + k * STEP_SECS)).copied())
                    .filter(|v| v.is_finite())
                    .reduce(f64::max)?;
                Some((actual - expected).max(0.0))
            })
            .collect();
        under.sort_by(f64::total_cmp);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let rank = ((under.len() + 1) as f64 * self.quantile).ceil() as usize;
        under.get(rank.checked_sub(1)?).copied()
    }

    /// Peak tokens per step expected in `(latest, latest + one step + horizon]`, from a
    /// series keyed by step start, without the margin. `None` when there is no
    /// season or the window holds less than one, so there is nothing to project from.
    #[must_use]
    pub fn peak(&self, by_step: &HashMap<i64, f64>, first: i64, latest: i64) -> Option<f64> {
        let season = self
            .season_secs
            .or_else(|| detect_season(by_step, first, latest))?;
        self.project(by_step, first, latest, season, true)
    }

    /// As [`Self::peak`], without the floor of the latest step: what is still to
    /// come. For a model that is asleep the latest step can only be demand from
    /// before it slept, and waking it for that undoes the sleep.
    #[must_use]
    pub fn ahead(&self, by_step: &HashMap<i64, f64>, first: i64, latest: i64) -> Option<f64> {
        let season = self
            .season_secs
            .or_else(|| detect_season(by_step, first, latest))?;
        self.project(by_step, first, latest, season, false)
    }

    /// The forecast for one season length; `floor` as in [`Self::peak`].
    pub(crate) fn project(
        &self,
        by_step: &HashMap<i64, f64>,
        first: i64,
        latest: i64,
        season_secs: i64,
        floor: bool,
    ) -> Option<f64> {
        let season = (season_secs / STEP_SECS).max(1) * STEP_SECS;
        if latest - first < season {
            return None;
        }
        let at = |t: i64| at(by_step, t);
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
                    .filter(|v| v.is_finite())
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
        season_secs: Some(3600),
        quantile: 0.95,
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
            season_secs: Some(3600),
            quantile: 0.95,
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
            season_secs: Some(7200),
            quantile: 0.95,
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
            season_secs: Some(3600),
            quantile: 0.95,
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

    const LEARN: Forecast = Forecast {
        horizon_secs: 600,
        season_secs: None,
        quantile: 0.95,
    };

    /// Uniform in (0, 1], the same for the same step every run.
    fn noise(k: i64) -> f64 {
        let mut z = k
            .cast_unsigned()
            .wrapping_add(1)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64 + f64::EPSILON
    }

    fn steps(n: i64, f: impl Fn(i64) -> f64) -> HashMap<i64, f64> {
        (0..n).map(|k| (k * 300, f(k))).collect()
    }

    #[test]
    fn detects_a_forty_minute_period() {
        let s = steps(100, |k| if k % 8 == 0 { 900.0 } else { 10.0 * noise(k) });
        assert_eq!(detect_season(&s, 0, 99 * 300), Some(2400));
    }

    #[test]
    fn detects_a_day_in_a_smooth_noisy_series() {
        let s = steps(4 * 288, |k| {
            let phase = (k % 288) as f64 / 288.0 * std::f64::consts::TAU;
            100.0 + 80.0 * phase.sin() + 10.0 * noise(k)
        });
        let got = detect_season(&s, 0, (4 * 288 - 1) * 300).unwrap();
        assert!((got - 86_400).abs() <= 900, "{got}");
    }

    #[test]
    fn a_flat_noisy_series_has_no_season_and_no_forecast() {
        let s = steps(600, |k| 100.0 + 20.0 * noise(k));
        let latest = 599 * 300;
        assert_eq!(detect_season(&s, 0, latest), None);
        assert_eq!(LEARN.peak(&s, 0, latest), None);
        assert_eq!(LEARN.learn(&s, 0, latest).margin, None);
    }

    #[test]
    fn too_little_history_learns_nothing() {
        for n in 0..8 {
            let s = steps(n, |k| if k % 4 == 0 { 9.0 } else { 0.0 });
            assert_eq!(detect_season(&s, 0, (n - 1).max(0) * 300), None);
        }
        // A season, but fewer errors than a 0.95 quantile needs.
        let s = steps(24, |k| if k % 8 == 0 { 900.0 } else { 0.0 });
        let l = LEARN.learn(&s, 0, 23 * 300);
        assert_eq!((l.season_secs, l.margin), (Some(2400), None));
        assert_eq!(detect_season(&HashMap::new(), 0, 0), None);
        let nan = steps(100, |k| if k % 8 == 0 { f64::NAN } else { f64::INFINITY });
        assert_eq!(detect_season(&nan, 0, 99 * 300), None);
        assert_eq!(DAY.peak(&nan, 0, 99 * 300), Some(0.0));
    }

    #[test]
    fn a_given_season_wins_over_the_one_in_the_data() {
        let s = steps(100, |k| if k % 8 == 0 { 900.0 } else { 0.0 });
        let l = DAY.learn(&s, 0, 99 * 300);
        assert_eq!((l.season_secs, l.detected), (Some(3600), false));
        let l = LEARN.learn(&s, 0, 99 * 300);
        assert_eq!((l.season_secs, l.detected), (Some(2400), true));
    }

    #[test]
    fn the_learned_margin_covers_about_its_quantile_of_held_out_steps() {
        let f = Forecast {
            season_secs: Some(86_400),
            ..LEARN
        };
        // A daily shape with exponential noise, so a new high is never ruled out.
        let s = steps(5 * 288, |k| {
            let phase = (k % 288) as f64 / 288.0 * std::f64::consts::TAU;
            200.0 + 100.0 * phase.sin() - 40.0 * noise(k).ln()
        });
        let split = 4 * 288 * 300;
        let margin = f.learn(&s, 0, split).margin.unwrap();
        let held_out: Vec<i64> = (4 * 288..5 * 288 - 3).map(|k| k * 300).collect();
        let covered = |margin: f64| {
            let hit = held_out
                .iter()
                .filter(|t| {
                    let limit = f.peak(&s, 0, **t).unwrap() + margin;
                    (1..=3).all(|k| s[&(**t + k * 300)] <= limit)
                })
                .count();
            hit as f64 / held_out.len() as f64
        };
        let (with, without) = (covered(margin), covered(0.0));
        assert!((with - 0.95).abs() <= 0.04, "{with}");
        assert!(without < with - 0.05, "{without} {with}");
    }
}
