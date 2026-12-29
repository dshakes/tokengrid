"""Hindsight audit: what did idle, mis-sized and walled-off committed capacity cost?

Run:  uv run --with scipy --with numpy research/killtests/hindsight.py

Replays one day four ways and prices the difference between them:
  A  as run today   deferrable work is walled off from committed capacity
  B  fill           deferrable work may use idle committed capacity
  C  resize only    commitments re-sized with perfect hindsight, wall still up
  D  resize + fill  both
  filling regret = A - B     money lost to idle commitments while batch paid elsewhere
  sizing regret  = B - D     money lost to the wrong commitment size, once filling is allowed
C against D shows whether deferrable work changes how much you should commit.

TOY numbers throughout. With real data, A is your bill and the rest are counterfactuals.

ponytail: the decomposition is sequential (fill first, then resize), so the split
depends on the order; use Shapley values if the two effects are close. No outage
constraints here; interactive routing in A is already cheapest-first.
"""

from dataclasses import replace

from planner_replay import BATCH_MISS, M_PER_UNIT, VOLL, build, score, toy

T = 96
DAY_M = T * M_PER_UNIT  # M tokens that 1 k tok/min delivers in the day if never idle
# $ per k tok/min per day. Toy: reserved API about $4/M at full use, own GPUs about $3/M.
FIXED = {"own-gpu-us": 4.32, "reserved-aws-us": 5.76, "own-gpu-eu": 4.32}


def run(fill: bool, resize: bool):
    pools, nodes, batches = toy(T)
    if not fill:
        batches = [replace(b, pools=[p for p in b.pools if p not in FIXED]) for b in batches]
    lp, v = build(pools, nodes, batches, T, secure=False, size=FIXED if resize else None)
    res = lp.solve()
    cost, unserved, unfinished, _ = score(pools, nodes, res, v)
    caps = {p.name: res.x[v["cap"][p.name]] if resize else p.cap for p in pools if p.name in FIXED}
    used = dict.fromkeys(caps, 0.0)
    for (_, pn, _), i in {**v["x"], **v["y"]}.items():
        if pn in used:
            used[pn] += res.x[i] * M_PER_UNIT
    total = cost + VOLL * unserved + BATCH_MISS * unfinished + sum(caps[p] * FIXED[p] for p in caps)
    util = sum(used.values()) / (sum(caps.values()) * DAY_M)
    return total, sum(caps.values()), util, sum(caps[p] * (1 - used[p] / (caps[p] * DAY_M)) * FIXED[p] for p in caps if caps[p] > 1e-9)


if __name__ == "__main__":
    cases = {
        "A as run today": run(fill=False, resize=False),
        "B fill": run(fill=True, resize=False),
        "C resize only": run(fill=False, resize=True),
        "D resize + fill": run(fill=True, resize=True),
    }
    print("TOY scenario. Shows the method, not a result.\n")
    print(f"{'case':<18}{'committed k tok/min':>21}{'utilization':>13}{'idle commitment $':>19}{'total $/day':>13}")
    for name, (total, cap, util, idle) in cases.items():
        print(f"{name:<18}{cap:>21,.0f}{util:>13.0%}{idle:>19,.0f}{total:>13,.0f}")
    a, b, c, d = (cases[k][0] for k in cases)
    print(f"\nfilling regret (A - B): ${a - b:,.0f}/day ({(a - b) / a:.0%} of today's cost)")
    print(f"sizing regret  (B - D): ${b - d:,.0f}/day ({(b - d) / a:.0%})")
    print(f"best commitment, interactive only: {cases['C resize only'][1]:,.0f} k tok/min; with deferrable work counted: {cases['D resize + fill'][1]:,.0f}")
    assert b <= a + 1e-6 and d <= b + 1e-6 and d <= c + 1e-6, "each relaxation can only lower cost"
    print("checks passed: each relaxation lowers cost or leaves it unchanged")
