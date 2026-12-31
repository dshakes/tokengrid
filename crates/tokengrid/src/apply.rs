//! Stage 3: apply an approved plan, one change at a time.
//!
//! Each step is its own canary: apply, wait, verify the fleet still meets its
//! latency target, and roll back and stop on the first failure. A step whose
//! starting point no longer matches the cluster is skipped, never forced.
//! Changes that free GPUs run before changes that need them, because a
//! reserved node has no spare GPU.

use std::time::Duration;

use anyhow::Result;
use opentelemetry::KeyValue;
use serde::Serialize;

use crate::trace;

/// One integer change on one target: replicas on a Deployment, GPUs in a Kueue
/// quota, a route's weight on a gateway. A positive change consumes capacity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Step {
    pub target: String,
    pub model: String,
    pub from: i32,
    pub to: i32,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Proposed {
        step: Step,
    },
    /// The cluster no longer matches the plan; nothing was changed.
    Stale {
        step: Step,
        found: i32,
    },
    Applied {
        step: Step,
    },
    Verified {
        step: Step,
        /// No request arrived while the change settled, so latency was not judged.
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        no_traffic: bool,
    },
    RolledBack {
        step: Step,
        reason: String,
    },
    /// Not attempted: it would use capacity that an earlier, stale step did not free.
    Skipped {
        step: Step,
    },
}

/// Something with integer settings that can be read and written by target name.
pub trait Adapter {
    fn get(&self, target: &str) -> impl Future<Output = Result<i32>>;
    fn set(&self, target: &str, n: i32) -> impl Future<Output = Result<()>>;
    /// How many of the target's replicas are ready, where that means something.
    /// A scale-up is not verified until they all are: a replica that cannot be
    /// scheduled leaves latency unchanged and would otherwise pass.
    fn ready(&self, _target: &str) -> impl Future<Output = Result<Option<i32>>> {
        async { Ok(None) }
    }
    /// Why replicas are not ready, in the platform's own words, when it says.
    fn why_not_ready(&self, _target: &str) -> impl Future<Output = Option<String>> {
        async { None }
    }
}

/// Says whether the fleet is still meeting its target.
pub trait Verifier {
    fn healthy(&self) -> impl Future<Output = Result<Health>>;
}

/// What the latency check found after a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Met,
    Missed,
    /// No request arrived in the window: nothing was harmed, and nothing was shown.
    NoTraffic,
}

/// Order steps so GPUs are freed before they are needed. `HTTPRoute` weights go the
/// other way, raised before lowered, so a rule is never left with no backend.
#[must_use]
pub fn ordered(mut steps: Vec<Step>) -> Vec<Step> {
    steps.retain(|s| s.from != s.to);
    steps.sort_by_key(|s| {
        let weight = s.target.starts_with("httproute/");
        let delta = s.to - s.from;
        (weight, if weight { -delta } else { delta })
    });
    steps
}

/// Apply `steps` in order. Returns the event log and whether every step held.
///
/// # Errors
/// Only when a rollback itself fails: the cluster may then be off-plan and a
/// person must look. Every other failure is rolled back and reported as an event.
pub async fn run<A: Adapter, V: Verifier>(
    steps: &[Step],
    adapter: &A,
    verifier: &V,
    settle: Duration,
) -> Result<(Vec<Event>, bool)> {
    let mut log = Vec::new();
    let mut stale = false;
    for step in steps {
        let _span = trace::span(
            "tokengrid.apply.step",
            [
                KeyValue::new("tokengrid.target", step.target.clone()),
                KeyValue::new("tokengrid.from", i64::from(step.from)),
                KeyValue::new("tokengrid.to", i64::from(step.to)),
            ],
        );
        log.push(Event::Proposed { step: step.clone() });
        if stale && step.to > step.from {
            trace::set("tokengrid.outcome", "skipped");
            log.push(Event::Skipped { step: step.clone() });
            continue;
        }
        let found = match adapter.get(&step.target).await {
            Ok(n) => n,
            Err(e) => {
                log.push(Event::RolledBack {
                    step: step.clone(),
                    reason: format!("could not read current state: {e:#}"),
                });
                return Ok((log, false));
            }
        };
        if found != step.from {
            log.push(Event::Stale {
                step: step.clone(),
                found,
            });
            stale = true;
            trace::set("tokengrid.outcome", "stale");
            continue;
        }
        let mut no_traffic = false;
        let outcome: Result<Option<String>> = async {
            adapter.set(&step.target, step.to).await?;
            log.push(Event::Applied { step: step.clone() });
            tokio::time::sleep(settle).await;
            if step.to > step.from {
                // New replicas get the settle time once more to become ready.
                let poll = (settle / 6).max(Duration::from_secs(1));
                let mut waited = Duration::ZERO;
                loop {
                    match adapter.ready(&step.target).await? {
                        Some(ready) if ready < step.to && waited < settle => {
                            tokio::time::sleep(poll).await;
                            waited += poll;
                        }
                        Some(ready) if ready < step.to => {
                            // Asked before the rollback removes the pods that say why.
                            let why = adapter
                                .why_not_ready(&step.target)
                                .await
                                .map(|w| format!(": {w}"))
                                .unwrap_or_default();
                            return Ok(Some(format!(
                                "only {ready} of {} replicas became ready{why}",
                                step.to
                            )));
                        }
                        _ => break,
                    }
                }
            }
            let health = verifier.healthy().await?;
            no_traffic = health == Health::NoTraffic;
            Ok((health == Health::Missed)
                .then(|| "latency target missed after the change".to_owned()))
        }
        .await;
        let reason = match outcome {
            Ok(None) => {
                trace::set("tokengrid.outcome", "verified");
                log.push(Event::Verified {
                    step: step.clone(),
                    no_traffic,
                });
                continue;
            }
            Ok(Some(reason)) => reason,
            Err(e) => format!("{e:#}"),
        };
        trace::set("tokengrid.outcome", "rolled_back");
        adapter.set(&step.target, step.from).await?;
        log.push(Event::RolledBack {
            step: step.clone(),
            reason,
        });
        return Ok((log, false));
    }
    Ok((log, true))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use anyhow::bail;

    use super::*;

    struct Fake {
        state: RefCell<HashMap<String, i32>>,
        fail_set: bool,
        /// The most replicas that ever become ready, as on a cluster with no free GPU.
        ready_cap: Option<i32>,
    }
    impl Fake {
        fn new(pairs: &[(&str, i32)]) -> Self {
            Self {
                state: RefCell::new(pairs.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()),
                fail_set: false,
                ready_cap: None,
            }
        }
        fn get(&self, t: &str) -> i32 {
            self.state.borrow()[t]
        }
    }
    impl Adapter for Fake {
        async fn get(&self, target: &str) -> Result<i32> {
            Ok(self.get(target))
        }
        async fn set(&self, target: &str, n: i32) -> Result<()> {
            if self.fail_set {
                bail!("api server said no");
            }
            self.state.borrow_mut().insert(target.to_owned(), n);
            Ok(())
        }
        async fn ready(&self, target: &str) -> Result<Option<i32>> {
            Ok(self.ready_cap.map(|cap| cap.min(self.get(target))))
        }
    }
    /// Healthy until `after` checks have been made.
    struct Health {
        calls: RefCell<u32>,
        fail_from: u32,
    }
    impl Verifier for Health {
        async fn healthy(&self) -> Result<super::Health> {
            *self.calls.borrow_mut() += 1;
            Ok(if *self.calls.borrow() < self.fail_from {
                super::Health::Met
            } else {
                super::Health::Missed
            })
        }
    }
    struct Quiet;
    impl Verifier for Quiet {
        async fn healthy(&self) -> Result<super::Health> {
            Ok(super::Health::NoTraffic)
        }
    }
    fn step(target: &str, from: i32, to: i32) -> Step {
        Step {
            target: target.to_owned(),
            model: target.to_owned(),
            from,
            to,
        }
    }
    const NOW: Duration = Duration::ZERO;

    #[tokio::test]
    async fn applies_and_verifies_each_step() {
        let a = Fake::new(&[("tail", 1), ("hot", 3)]);
        let v = Health {
            calls: RefCell::new(0),
            fail_from: 99,
        };
        let (log, ok) = run(&[step("tail", 1, 0), step("hot", 3, 4)], &a, &v, NOW)
            .await
            .unwrap();
        assert!(ok);
        assert_eq!((a.get("tail"), a.get("hot")), (0, 4));
        assert_eq!(
            log.iter()
                .filter(|e| matches!(e, Event::Verified { .. }))
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn rolls_back_and_stops_at_the_first_unhealthy_step() {
        let a = Fake::new(&[("a", 2), ("b", 2)]);
        let v = Health {
            calls: RefCell::new(0),
            fail_from: 1,
        };
        let (log, ok) = run(&[step("a", 2, 1), step("b", 2, 1)], &a, &v, NOW)
            .await
            .unwrap();
        assert!(!ok);
        assert_eq!(
            (a.get("a"), a.get("b")),
            (2, 2),
            "first restored, second never touched"
        );
        assert!(matches!(log.last(), Some(Event::RolledBack { .. })));
    }

    #[tokio::test]
    async fn a_scale_up_whose_replicas_never_become_ready_is_rolled_back() {
        let fake = Fake {
            ready_cap: Some(3),
            ..Fake::new(&[("hot", 3)])
        };
        let health = Health {
            calls: RefCell::new(0),
            fail_from: 99,
        };
        let (log, ok) = run(&[step("hot", 3, 4)], &fake, &health, NOW)
            .await
            .unwrap();
        assert!(!ok);
        assert_eq!(fake.get("hot"), 3);
        assert!(
            matches!(log.last(), Some(Event::RolledBack { reason, .. }) if reason.contains("3 of 4"))
        );
    }

    #[tokio::test]
    async fn a_stale_step_is_skipped_not_forced() {
        let a = Fake::new(&[("a", 5)]);
        let v = Health {
            calls: RefCell::new(0),
            fail_from: 99,
        };
        let (log, ok) = run(&[step("a", 2, 1)], &a, &v, NOW).await.unwrap();
        assert!(ok);
        assert_eq!(a.get("a"), 5);
        assert!(matches!(log.last(), Some(Event::Stale { found: 5, .. })));
    }

    #[tokio::test]
    async fn after_a_stale_step_nothing_that_consumes_capacity_runs() {
        let a = Fake::new(&[("sleep", 5), ("quota", 2), ("down", 3)]);
        let v = Health {
            calls: RefCell::new(0),
            fail_from: 99,
        };
        let steps = [step("sleep", 1, 0), step("down", 3, 2), step("quota", 2, 3)];
        let (log, ok) = run(&steps, &a, &v, NOW).await.unwrap();
        assert!(ok);
        assert_eq!((a.get("down"), a.get("quota")), (2, 2));
        assert!(matches!(log.last(), Some(Event::Skipped { .. })));
    }

    #[tokio::test]
    async fn a_failed_rollback_is_an_error_not_a_quiet_event() {
        let mut a = Fake::new(&[("a", 2)]);
        a.fail_set = true;
        let v = Health {
            calls: RefCell::new(0),
            fail_from: 99,
        };
        assert!(run(&[step("a", 2, 1)], &a, &v, NOW).await.is_err());
    }

    #[test]
    fn raises_an_httproute_weight_before_lowering_another() {
        let o = ordered(vec![
            step("httproute/chat/0/a", 100, 0),
            step("httproute/chat/0/b", 0, 100),
        ]);
        assert_eq!((o[0].to, o[1].to), (100, 0));
    }

    #[test]
    fn frees_gpus_before_using_them_and_drops_no_ops() {
        let o = ordered(vec![
            step("up", 3, 4),
            step("same", 2, 2),
            step("sleep", 1, 0),
        ]);
        assert_eq!(
            o.iter().map(|s| s.target.as_str()).collect::<Vec<_>>(),
            ["sleep", "up"]
        );
    }

    #[tokio::test]
    async fn a_change_with_no_traffic_is_kept_and_recorded_as_unjudged() {
        let a = Fake::new(&[("tail", 1)]);
        let (log, ok) = run(&[step("tail", 1, 0)], &a, &Quiet, NOW).await.unwrap();
        assert!(ok);
        assert_eq!(a.get("tail"), 0);
        assert!(log.iter().any(|e| matches!(
            e,
            Event::Verified {
                no_traffic: true,
                ..
            }
        )));
        let written = serde_json::to_string(&log).unwrap();
        assert!(written.contains("\"no_traffic\":true"));
    }
}
