//! Stage 4: split one model's traffic across routes (own GPUs, providers).
//!
//! Cheapest route first, each up to its limit less headroom. A route whose
//! error rate is above the ceiling gets nothing. The result is a set of
//! integer weights that a gateway applies; requests never pass through here.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize)]
pub struct Route {
    /// The deployment id in the gateway's configuration.
    pub name: String,
    /// Price per million output tokens. Use 0 for reserved GPUs already paid for.
    pub price_per_mtok: f64,
    /// Tokens per minute this route may carry (quota, or measured GPU capacity).
    pub tokens_per_min_limit: f64,
    /// Observed share of failed requests, 0 to 1.
    #[serde(default)]
    pub error_rate: f64,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Share {
    pub name: String,
    /// Percent of traffic. Weights sum to 100 unless no route is usable.
    pub weight: u32,
    pub tokens_per_min: f64,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Split {
    pub shares: Vec<Share>,
    /// Demand no usable route had room for. Above zero means buy or shed.
    pub unserved_tokens_per_min: f64,
    pub hourly_cost: f64,
}

#[must_use]
pub fn split(
    demand_tokens_per_min: f64,
    routes: &[Route],
    headroom: f64,
    max_error_rate: f64,
) -> Split {
    let mut order: Vec<&Route> = routes.iter().collect();
    order.sort_by(|a, b| {
        a.price_per_mtok
            .total_cmp(&b.price_per_mtok)
            .then(a.name.cmp(&b.name))
    });
    let mut left = demand_tokens_per_min.max(0.0);
    let mut carried: Vec<(&Route, f64)> = Vec::new();
    for r in order {
        let room = if r.error_rate > max_error_rate {
            0.0
        } else {
            (r.tokens_per_min_limit / (1.0 + headroom)).max(0.0)
        };
        let take = left.min(room);
        left -= take;
        carried.push((r, take));
    }
    let served: f64 = carried.iter().map(|(_, t)| t).sum();
    // Largest-remainder rounding so the weights sum to exactly 100.
    let mut weights: Vec<(usize, u32, f64)> = carried
        .iter()
        .enumerate()
        .map(|(i, (_, t))| {
            let exact = if served > 0.0 {
                t / served * 100.0
            } else {
                0.0
            };
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            (i, exact.floor() as u32, exact.fract())
        })
        .collect();
    if served > 0.0 {
        let short = 100 - weights.iter().map(|w| w.1).sum::<u32>();
        weights.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
        for w in weights.iter_mut().take(short as usize) {
            w.1 += 1;
        }
        weights.sort_by_key(|w| w.0);
    }
    Split {
        hourly_cost: carried
            .iter()
            .map(|(r, t)| t * 60.0 / 1e6 * r.price_per_mtok)
            .sum(),
        shares: carried
            .iter()
            .zip(&weights)
            .map(|((r, t), w)| Share {
                name: r.name.clone(),
                weight: w.1,
                tokens_per_min: *t,
            })
            .collect(),
        unserved_tokens_per_min: left,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(name: &str, price: f64, limit: f64, errors: f64) -> Route {
        Route {
            name: name.into(),
            price_per_mtok: price,
            tokens_per_min_limit: limit,
            error_rate: errors,
        }
    }
    fn weights(s: &Split) -> Vec<(&str, u32)> {
        s.shares
            .iter()
            .map(|x| (x.name.as_str(), x.weight))
            .collect()
    }

    #[test]
    fn fills_own_gpus_first_then_the_cheaper_provider() {
        let routes = [
            route("pricey", 10.0, 1e6, 0.0),
            route("gpus", 0.0, 6000.0, 0.0),
            route("cheap", 2.0, 3000.0, 0.0),
        ];
        let s = split(10_000.0, &routes, 0.0, 0.05);
        assert_eq!(weights(&s), [("gpus", 60), ("cheap", 30), ("pricey", 10)]);
        assert!(s.unserved_tokens_per_min.abs() < 1e-9);
        // 3000 tok/min at $2 and 1000 at $10, per hour.
        assert!((s.hourly_cost - (0.18 * 2.0 + 0.06 * 10.0)).abs() < 1e-9);
    }

    #[test]
    fn an_unreliable_route_gets_nothing() {
        let routes = [
            route("flaky", 1.0, 1e6, 0.2),
            route("steady", 5.0, 1e6, 0.0),
        ];
        assert_eq!(
            weights(&split(1000.0, &routes, 0.0, 0.05)),
            [("flaky", 0), ("steady", 100)]
        );
    }

    #[test]
    fn headroom_keeps_each_route_below_its_limit() {
        let routes = [route("a", 0.0, 1200.0, 0.0), route("b", 1.0, 1200.0, 0.0)];
        let s = split(1500.0, &routes, 0.2, 0.05);
        assert_eq!(weights(&s), [("a", 67), ("b", 33)]);
    }

    #[test]
    fn demand_beyond_every_limit_is_reported_not_hidden() {
        let s = split(5000.0, &[route("a", 0.0, 1000.0, 0.0)], 0.0, 0.05);
        assert_eq!(weights(&s), [("a", 100)]);
        assert!((s.unserved_tokens_per_min - 4000.0).abs() < 1e-9);
    }

    #[test]
    fn weights_always_sum_to_100() {
        let routes = [
            route("a", 0.0, 1.0, 0.0),
            route("b", 0.0, 1.0, 0.0),
            route("c", 0.0, 1.0, 0.0),
        ];
        assert_eq!(
            split(3.0, &routes, 0.0, 0.05)
                .shares
                .iter()
                .map(|x| x.weight)
                .sum::<u32>(),
            100
        );
    }

    #[test]
    fn no_usable_route_gives_zero_weights() {
        let s = split(100.0, &[route("flaky", 1.0, 1e6, 0.9)], 0.0, 0.05);
        assert_eq!(
            (weights(&s), s.unserved_tokens_per_min),
            (vec![("flaky", 0)], 100.0)
        );
    }
}
