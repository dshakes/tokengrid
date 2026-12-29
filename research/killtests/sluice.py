"""Sluice prototype: fill idle committed capacity with deferrable work, with a
stated limit on harm to interactive traffic.

Run:  python3 research/killtests/sluice.py          (about a minute)

Setting. One provider commitment of C tokens/min. Interactive demand is bursty,
has a daily shape, and changes character halfway through (more traffic, more
noise, more spikes). Deferrable work is unlimited. Once admitted, a deferrable
request cannot be stopped: it holds capacity for H minutes. A harm minute is one
where deferrable work is running and total load exceeds C, so interactive
requests are refused that would not have been.

Policies.
  static, lagged   fill up to a fixed utilization threshold, reading a utilization
                   metric that is 5 minutes old (the published playbook pattern)
  static, local    the same threshold, with load metered locally and no delay
  sluice        admit only what fits under: recent interactive peak
                   + margin x recent volatility x sqrt(H) + work already admitted.
                   After every minute: margin += step x (harm - target).
                   That one line is the guarantee: over time the harm rate is
                   pulled to the target whatever the traffic does.

The static thresholds are tuned on the first half to fill as much as possible
within the target, then judged on the second half. "hindsight" is the best
static threshold chosen on the second half itself, which no real operator has.

SYNTHETIC traffic. This shows whether the mechanism behaves as designed. It says
nothing about how much fill a real commitment would yield.

ponytail: one commitment, one holding time per run, unlimited backlog, C known.
Next: mixed request sizes with a margin per size class, C estimated from refusals.
"""

from __future__ import annotations

import math
import random

C = 1000.0  # committed capacity, k tokens/min
LAG = 5  # minutes of delay on the provider's utilization metric


def demand(days: int, seed: int = 3) -> list[float]:
    rng = random.Random(seed)
    n, out, x, spike = days * 1440, [], 0.0, 0
    for t in range(n):
        late = t >= n // 2
        hour = (t % 1440) / 60
        base = 0.22 + 0.48 * math.exp(-((hour - 14) ** 2) / (2 * 3.5**2))
        weekend = 0.7 if (t // 1440) % 7 >= 5 else 1.0
        x = 0.9 * x + rng.gauss(0, (0.10 if late else 0.05) * math.sqrt(1 - 0.81))
        if spike:
            spike -= 1
        elif rng.random() < (1 / 1500 if late else 1 / 4000):
            spike = rng.randint(5, 20)
        out.append(
            C
            * base
            * weekend
            * (1.12 if late else 1.0)
            * math.exp(x)
            * (1.4 if spike else 1.0)
        )
    return out


class Static:
    def __init__(self, theta: float, lag: int):
        self.theta, self.lag = theta, lag

    def rate(self, t, d, inflight, util):
        if t <= self.lag:
            return 0.0
        if self.lag:
            return self.theta * C - util[t - 1 - self.lag]
        return self.theta * C - d[t - 1] - inflight

    def feedback(self, t, d, harm):
        pass


class Sluice:
    def __init__(self, target: float, hold: int, step: float = 1.0):
        self.target, self.step, self.scale = target, step, math.sqrt(hold)
        self.margin, self.vol = 4.0, 0.05 * C

    def rate(self, t, d, inflight, util):
        if t < 3:
            return 0.0
        bound = max(d[t - 3 : t]) + self.margin * self.vol * self.scale
        return C - bound - inflight

    def feedback(self, t, d, harm):
        if t:
            self.vol += 0.01 * (abs(d[t] - d[t - 1]) - self.vol)
        self.margin = max(0.0, self.margin + self.step * (harm - self.target))


def simulate(d: list[float], hold: int, policy):
    """Returns per half: (harm minutes / minutes, deferrable tokens served / idle tokens)."""
    n, half = len(d), len(d) // 2
    ending = [0.0] * (n + hold + 1)
    util: list[float] = []
    inflight = 0.0
    harm, fill, idle = [0, 0], [0.0, 0.0], [0.0, 0.0]
    for t in range(n):
        inflight -= ending[t]
        a = max(0.0, policy.rate(t, d, inflight, util))  # policy may read only the past
        inflight += a
        ending[t + hold] += a
        load = d[t] + inflight
        over = inflight > 1e-9 and load > C
        h = t >= half
        harm[h] += over
        fill[h] += inflight * C / load if over else inflight
        idle[h] += max(0.0, C - d[t])
        util.append(load)
        policy.feedback(t, d, over)
    return [(harm[i] / half, fill[i] / idle[i]) for i in (0, 1)]


def best_static(runs, target: float, half: int):
    """Highest-fill threshold whose harm in the given half is within target."""
    ok = [(r[half][1], theta) for theta, r in runs.items() if r[half][0] <= target]
    return max(ok)[1] if ok else min(runs)


if __name__ == "__main__":
    d = demand(days=120)
    thetas = [round(0.40 + 0.03 * i, 2) for i in range(20)]
    print("SYNTHETIC traffic. Harm = share of minutes in which fill caused refusals.\n")
    worst_miss, wins = 0.0, []
    for hold in (1, 5, 15):
        static = {
            name: {th: simulate(d, hold, Static(th, lag)) for th in thetas}
            for name, lag in (("static, lagged", LAG), ("static, local", 0))
        }
        for target in (0.01, 0.001):
            print(f"hold {hold} min, target harm {target:.1%}")
            print(
                f"  {'policy':<26}{'harm before shift':>19}{'harm after shift':>18}{'idle filled after':>19}"
            )
            rows = {}
            for name, runs in static.items():
                rows[name] = runs[best_static(runs, target, 0)]
            rows["static, local, hindsight"] = static["static, local"][
                best_static(static["static, local"], target, 1)
            ]
            rows["sluice"] = simulate(d, hold, Sluice(target, hold))
            for name, ((h0, _), (h1, f1)) in rows.items():
                flag = "  over target" if h1 > 1.5 * target else ""
                print(f"  {name:<26}{h0:>19.2%}{h1:>18.2%}{f1:>19.0%}{flag}")
            fg = rows["sluice"]
            worst_miss = max(worst_miss, fg[0][0] / target, fg[1][0] / target)
            wins.append(fg[1][1] - rows["static, local, hindsight"][1][1])
            print()
    print(f"sluice harm, worst case across runs: {worst_miss:.2f}x its target")
    print(
        f"sluice fill minus best hindsight static threshold: {min(wins):+.0%} to {max(wins):+.0%} of idle capacity"
    )
    assert worst_miss <= 1.5, (
        "sluice must hold its harm target through the traffic shift"
    )
    print("check passed: sluice held its target before and after the shift")
