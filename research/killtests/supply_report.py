"""Kill test 1: is a provider quota worth its face value, and do sources fail together?

Run:   python3 research/killtests/supply_report.py requests.csv --quota bedrock-us=2000000 --quota anthropic=4000000
Check: python3 research/killtests/supply_report.py --selftest

Input: one row per request attempt, from your own gateway or application logs.
  ts      epoch seconds or ISO-8601
  pool    the source the attempt went to (provider + account + region + model)
  status  HTTP status; blank or 0 = timeout / no response
  tokens  optional; tokens billed for the attempt. Without it, requests are counted
          and --quota must be given in requests/min.

Two questions, answered per minute:
  firm fraction   In minutes where a pool refused (429) at least --share of attempts,
                  how many tokens/min did it admit, as a fraction of its quota?
                  Below 1.0 means the quota is not fully deliverable when you need it.
  joint failure   lift = P(A and B both bad) / (P(A bad) * P(B bad)). A minute is bad
                  when at least --share of attempts failed (5xx, 529, timeout).
                  lift 1 = independent; above 1 = they fail together.
                  95% interval from a bootstrap over whole hours, because outages are bursts.

Verdict (thresholds fixed before looking at data):
  KEEP          some pool's firm fraction < 0.95, or some pair's lift interval is entirely above 1
  DROP          every firm fraction >= 0.95 and every pair's interval contains 1 and tops out below 2
  INCONCLUSIVE  too few refusals or failures to say; collect more weeks

ponytail: stdlib only, everything in memory, 429 = refusal and 5xx/timeout = failure.
A 429 can also come from a limit other than the one in --quota (requests/min, input vs
output tokens); check which limit bound before trusting a low firm fraction.
"""

from __future__ import annotations

import argparse
import csv
import random
import statistics
from collections import defaultdict
from datetime import datetime
from itertools import combinations

N, REFUSED, FAILED, ADMITTED = range(4)  # per-minute counters; ADMITTED is in tokens


def minute_of(ts: str) -> int:
    try:
        return int(float(ts)) // 60
    except ValueError:
        return int(datetime.fromisoformat(ts).timestamp()) // 60


def aggregate(rows) -> dict[str, dict[int, list[float]]]:
    pools: dict[str, dict[int, list[float]]] = defaultdict(
        lambda: defaultdict(lambda: [0, 0, 0, 0.0])
    )
    for row in rows:
        m = pools[row["pool"]][minute_of(row["ts"])]
        status = int(row.get("status") or 0)
        m[N] += 1
        if status == 429:
            m[REFUSED] += 1
        elif status == 0 or status >= 500:
            m[FAILED] += 1
        elif status < 400:
            m[ADMITTED] += float(row.get("tokens") or 1)
    return pools


def firm(minutes: dict[int, list[float]], quota: float, share: float, min_req: int):
    """(minutes at the ceiling, median admitted per minute there / quota)."""
    at_ceiling = [
        m[ADMITTED]
        for m in minutes.values()
        if m[N] >= min_req and m[REFUSED] / m[N] >= share
    ]
    if not at_ceiling:
        return 0, None
    return len(at_ceiling), statistics.median(at_ceiling) / quota


def lift_of(hours: list[tuple[int, int, int, int]]) -> float | None:
    n, a, b, ab = (sum(h[i] for h in hours) for i in range(4))
    return ab * n / (a * b) if a and b else None


def joint(ma, mb, share: float, min_req: int, rng: random.Random, resamples=1000):
    """(joint bad minutes, lift, 95% low, 95% high) over minutes where both pools had traffic."""
    by_hour: dict[int, list[int]] = defaultdict(lambda: [0, 0, 0, 0])
    for minute in ma.keys() & mb.keys():
        a, b = ma[minute], mb[minute]
        if a[N] < min_req or b[N] < min_req:
            continue
        bad_a, bad_b = a[FAILED] / a[N] >= share, b[FAILED] / b[N] >= share
        h = by_hour[minute // 60]
        h[0] += 1
        h[1] += bad_a
        h[2] += bad_b
        h[3] += bad_a and bad_b
    hours = [tuple(h) for h in by_hour.values()]
    point = lift_of(hours) if hours else None
    if point is None:
        return 0, None, None, None
    boots = sorted(
        v
        for _ in range(resamples)
        if (v := lift_of(rng.choices(hours, k=len(hours)))) is not None
    )
    if len(boots) < resamples // 2:  # too few bad minutes for an interval
        return sum(h[3] for h in hours), point, None, None
    return (
        sum(h[3] for h in hours),
        point,
        boots[int(0.025 * len(boots))],
        boots[int(0.975 * len(boots)) - 1],
    )


def report(pools, quotas: dict[str, float], share=0.05, min_req=20, seed=7):
    rng = random.Random(seed)
    keep, inconclusive = [], []
    out = {"firm": {}, "lift": {}}
    print(f"{'pool':<24}{'minutes':>9}{'at ceiling':>12}{'firm fraction':>15}")
    for name, minutes in sorted(pools.items()):
        if name not in quotas:
            print(f"{name:<24}{len(minutes):>9}{'-':>12}{'no --quota':>15}")
            continue
        n, frac = firm(minutes, quotas[name], share, min_req)
        out["firm"][name] = frac
        if n < 30:
            inconclusive.append(f"{name}: only {n} minutes at its ceiling")
            print(f"{name:<24}{len(minutes):>9}{n:>12}{'too few':>15}")
            continue
        print(f"{name:<24}{len(minutes):>9}{n:>12}{frac:>15.2f}")
        if frac < 0.95:
            keep.append(f"{name} delivers {frac:.0%} of its quota at the ceiling")
    print(f"\n{'pair':<40}{'joint bad min':>14}{'lift':>8}{'95% interval':>18}")
    for a, b in combinations(sorted(pools), 2):
        n, point, lo, hi = joint(pools[a], pools[b], share, min_req, rng)
        out["lift"][a, b] = (point, lo, hi)
        pair = f"{a} + {b}"
        if lo is None:
            inconclusive.append(f"{pair}: too few bad minutes")
            print(f"{pair:<40}{n:>14}{'-':>8}{'too few':>18}")
            continue
        print(f"{pair:<40}{n:>14}{point:>8.1f}{f'{lo:.1f} to {hi:.1f}':>18}")
        if lo > 1:
            keep.append(f"{pair} fail together {point:.0f}x more than chance")
        elif hi >= 2:
            inconclusive.append(f"{pair}: interval too wide ({lo:.1f} to {hi:.1f})")
    verdict = "KEEP" if keep else "INCONCLUSIVE" if inconclusive else "DROP"
    print(f"\nverdict: {verdict}")
    for line in keep or inconclusive:
        print(f"  - {line}")
    out["verdict"] = verdict
    return out


def selftest():
    """Synthetic 60 days: a and b share an outage cause, c is independent; a refuses at 70% of quota."""
    rng = random.Random(1)
    pools = {p: {} for p in "abc"}
    for hour in range(60 * 24):
        common = rng.random() < 0.03
        down = {p: rng.random() < 0.03 for p in "abc"}
        down["a"] |= common
        down["b"] |= common
        shared_start = rng.randrange(40)
        start = {p: shared_start if common else rng.randrange(40) for p in "abc"}
        for i in range(60):
            for p in "abc":
                n = rng.randint(400, 900)
                bad = down[p] and start[p] <= i < start[p] + 20
                failed = int(n * 0.5) if bad else 0
                ok = n - failed
                admitted = min(ok, 700) if p == "a" else ok
                pools[p][hour * 60 + i] = [n, ok - admitted, failed, float(admitted)]
    out = report(pools, {"a": 1000, "b": 1000, "c": 1000})
    assert abs(out["firm"]["a"] - 0.70) < 0.02, out["firm"]
    assert out["lift"]["a", "b"][1] > 1, "shared cause must be detected"
    assert out["lift"]["a", "c"][1] <= 1, "independent pair must not be flagged"
    assert out["verdict"] == "KEEP"
    print("selftest passed")


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("csv", nargs="?")
    ap.add_argument("--quota", action="append", default=[], metavar="POOL=PER_MIN")
    ap.add_argument("--share", type=float, default=0.05)
    ap.add_argument("--min-req", type=int, default=20)
    ap.add_argument("--selftest", action="store_true")
    args = ap.parse_args()
    if args.selftest:
        selftest()
    elif not args.csv:
        ap.error("give a CSV of request attempts, or --selftest")
    else:
        quotas = {k: float(v) for k, v in (q.split("=", 1) for q in args.quota)}
        with open(args.csv, newline="") as f:
            report(aggregate(csv.DictReader(f)), quotas, args.share, args.min_req)
