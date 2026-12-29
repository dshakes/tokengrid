"""Kill test 2: does a failure-aware planner beat cheapest-first routing with fixed headroom?

Run:   uv run --with scipy --with numpy research/killtests/planner_replay.py --replay [--scenario s.json]
Also:  (no flags) walk through the toy plan; --scale times larger random instances;
       --dump-scenario prints the toy scenario as JSON, the template for your own.

The built-in scenario uses TOY numbers: it shows the test runs, not the answer.
A real answer needs a scenario built from real demand traces, quotas and prices
(15-minute steps, k tokens/min).

--replay compares two ways to plan the same day:
  planner    the LP below, required to survive the loss of any one source group
  baseline   cheapest-first routing with the same fixed headroom held back on every
             pool, swept from 0% to 50%. It is solved as an LP too, so it is the best
             any priority list with that headroom could do.
Both are then hit with every single-group outage. The planner must be at least
--win (default 10%) cheaper than the cheapest baseline that protects traffic as
well as it does. Otherwise the verdict is to ship the baseline and drop the planner.

The model plans inference routing the way a grid operator dispatches generators.

  pool          a source of tokens/min (owned GPUs, a reservation, an on-demand API)
  node          a demand point: (model class, region, service class)
  arc           a (node, pool) pair policy allows (residency, latency)
  contingency   loss of one source group (a provider, a cloud, a cluster)

Model (LP, HiGHS):
  minimise   energy cost + value-of-lost-load * unserved + penalty * unfinished batch
  subject to demand balance per node and step            (dual = token price at that node/time)
             pool capacity                                (dual = what one more unit of that pool is worth)
             ramp: a rate-limited pool can only grow (1+phi)x + rho per step
             batch energy delivered inside its window     (deferrable load)
             for every contingency k: a post-contingency dispatch exists on the
             surviving pools, where each pool can pick up only what its ramp
             limit allows from its pre-contingency load   (N-1 security)

Batch is preemptible, so in a contingency its capacity is released to
interactive load: deferrable work doubles as reserve.

ponytail: one model class, dense python loops to build the matrix, no
commitment/startup binaries. Upgrade path: MILP for cold start and commitment
terms, per-model-class blocks, column generation if arcs explode.
"""

from __future__ import annotations

import argparse
import json
import math
import random
import time
from dataclasses import asdict, dataclass, field, replace

import numpy as np
from scipy.optimize import linprog
from scipy.sparse import coo_matrix

STEP_MIN = 15
M_PER_UNIT = STEP_MIN / 1000.0  # 1 k-token/min held for one step = 0.015 M tokens
VOLL = 500.0  # $/M tokens of unserved interactive demand
BATCH_MISS = 60.0  # $/M tokens of batch not finished by its deadline


@dataclass
class Pool:
    name: str
    cap: float  # k tokens/min
    price: float  # $/M tokens, marginal
    group: str  # contingency group
    zone: str
    phi: float = math.inf  # ramp: next <= (1+phi)*prev + rho ; inf = warm, no limit
    rho: float = 0.0
    batch_only: bool = False


@dataclass
class Node:
    name: str
    zone: str
    demand: list[float]  # k tokens/min per step
    pools: dict[str, float] = field(default_factory=dict)  # pool -> price adder


@dataclass
class Batch:
    name: str
    volume: float  # M tokens
    start: int
    end: int  # exclusive
    pools: list[str]


class LP:
    def __init__(self) -> None:
        self.c: list[float] = []
        self.lb: list[float] = []
        self.ub: list[float | None] = []
        self.rows = {"eq": ([], [], [], []), "ub": ([], [], [], [])}  # r, c, v, rhs
        self.tags = {"eq": [], "ub": []}

    def var(self, cost: float = 0.0, ub: float | None = None) -> int:
        self.c.append(cost)
        self.lb.append(0.0)
        self.ub.append(ub)
        return len(self.c) - 1

    def add(
        self, kind: str, terms: list[tuple[int, float]], rhs: float, tag: tuple
    ) -> None:
        r, c, v, b = self.rows[kind]
        i = len(b)
        for j, a in terms:
            r.append(i)
            c.append(j)
            v.append(a)
        b.append(rhs)
        self.tags[kind].append(tag)

    def solve(self):
        n = len(self.c)
        mats = {}
        for kind, (r, c, v, b) in self.rows.items():
            mats[kind] = (
                (coo_matrix((v, (r, c)), shape=(len(b), n)).tocsr(), np.array(b))
                if b
                else (None, None)
            )
        res = linprog(
            self.c,
            A_ub=mats["ub"][0],
            b_ub=mats["ub"][1],
            A_eq=mats["eq"][0],
            b_eq=mats["eq"][1],
            bounds=list(zip(self.lb, self.ub)),
            method="highs",
        )
        if res.status != 0:
            raise RuntimeError(res.message)
        return res


def build(
    pools: list[Pool],
    nodes: list[Node],
    batches: list[Batch],
    T: int,
    secure: bool,
    fix=None,
    size=None,
):
    """fix: optional dict of pre-contingency flows to pin (to test an existing plan).
    size: optional {pool: $ per k tok/min for the whole horizon}; those pools' capacity
    becomes a decision instead of a given (how much to commit)."""
    lp = LP()
    capvar = {pn: lp.var(cost) for pn, cost in (size or {}).items()}
    P = {p.name: p for p in pools}
    groups = sorted({p.group for p in pools if not p.batch_only}) if secure else []
    x, y, u, z = {}, {}, {}, {}
    for d in nodes:
        for t in range(T):
            u[d.name, t] = lp.var(VOLL * M_PER_UNIT)
            for pn, adder in d.pools.items():
                x[d.name, pn, t] = lp.var((P[pn].price + adder) * M_PER_UNIT)
    for j in batches:
        z[j.name] = lp.var(BATCH_MISS)
        for pn in j.pools:
            for t in range(j.start, j.end):
                y[j.name, pn, t] = lp.var(P[pn].price * M_PER_UNIT)
    if fix:
        for key, val in fix.items():
            idx = (x if len(key) == 3 and key in x else y).get(key)
            if idx is not None:
                lp.lb[idx] = lp.ub[idx] = val

    def load_terms(pn: str, t: int, sign: float = 1.0):
        terms = [(x[d.name, pn, t], sign) for d in nodes if (d.name, pn, t) in x]
        terms += [(y[j.name, pn, t], sign) for j in batches if (j.name, pn, t) in y]
        return terms

    for d in nodes:
        for t in range(T):
            lp.add(
                "eq",
                [(x[d.name, pn, t], 1.0) for pn in d.pools] + [(u[d.name, t], 1.0)],
                d.demand[t],
                ("price", d.name, t),
            )
    for j in batches:
        terms = [
            (y[j.name, pn, t], M_PER_UNIT)
            for pn in j.pools
            for t in range(j.start, j.end)
        ]
        lp.add("eq", terms + [(z[j.name], 1.0)], j.volume, ("batch", j.name))
    for p in pools:
        for t in range(T):
            if p.name in capvar:
                lp.add("ub", load_terms(p.name, t) + [(capvar[p.name], -1.0)], 0.0, ("cap", p.name, t))
            else:
                lp.add("ub", load_terms(p.name, t), p.cap, ("cap", p.name, t))
            if t and math.isfinite(p.phi):
                lp.add(
                    "ub",
                    load_terms(p.name, t) + load_terms(p.name, t - 1, -(1 + p.phi)),
                    p.rho,
                    ("ramp", p.name, t),
                )

    shed = {}
    for k in groups:
        for t in range(T):
            xk = {}
            for d in nodes:
                s = shed[k, d.name, t] = lp.var(VOLL * M_PER_UNIT)
                terms = [(s, 1.0)]
                for pn in d.pools:
                    if P[pn].group != k and not P[pn].batch_only:
                        xk[d.name, pn] = lp.var()
                        terms.append((xk[d.name, pn], 1.0))
                lp.add("eq", terms, d.demand[t], ("post", k, d.name, t))
            for p in pools:
                mine = [(v, 1.0) for (dn, pn), v in xk.items() if pn == p.name]
                if not mine:
                    continue
                lp.add("ub", mine, p.cap, ("postcap", k, p.name, t))
                if math.isfinite(
                    p.phi
                ):  # pickup limited by the pool's ramp from its current load
                    lp.add(
                        "ub",
                        mine + load_terms(p.name, t, -(1 + p.phi)),
                        p.rho,
                        ("pickup", k, p.name, t),
                    )
    return lp, dict(x=x, y=y, u=u, z=z, shed=shed, cap=capvar)


def diurnal(T: int, base: float, peak: float, peak_hour: float) -> list[float]:
    out = []
    for t in range(T):
        h = t * STEP_MIN / 60
        out.append(
            base + (peak - base) * math.exp(-((h - peak_hour) ** 2) / (2 * 3.2**2))
        )
    return out


def toy(T: int = 96, uplift: float = 1.0):
    pools = [
        Pool("own-gpu-us", 450, 0.3, "own-us", "us"),
        Pool("reserved-aws-us", 250, 0.0, "aws", "us"),
        Pool("ondemand-a-us", 600, 9.0, "provider-a", "us", phi=0.5, rho=50),
        Pool("ondemand-b-us", 500, 11.0, "provider-b", "us", phi=0.5, rho=50),
        Pool("own-gpu-eu", 220, 0.3, "own-eu", "eu"),
        Pool("ondemand-aws-eu", 300, 10.0, "aws", "eu", phi=0.5, rho=30),
        Pool("ondemand-b-eu", 250, 12.0, "provider-b", "eu", phi=0.5, rho=30),
        Pool("batch-api", 2000, 4.5, "batch-api", "us", batch_only=True),
    ]
    us = [p.name for p in pools if p.zone == "us" and not p.batch_only]
    eu = [p.name for p in pools if p.zone == "eu"]
    nodes = [
        Node(
            "chat/us",
            "us",
            [v * uplift for v in diurnal(T, 300, 900, 13)],
            {**{p: 0.0 for p in us}, **{p: 1.0 for p in eu}},
        ),
        Node(
            "chat/eu",
            "eu",
            [v * uplift for v in diurnal(T, 100, 350, 9)],
            {p: 0.0 for p in eu},
        ),  # residency: EU pools only
    ]
    batches = [
        Batch("eval-matrix", 150.0, 0, T, us + eu + ["batch-api"]),
        Batch(
            "regulated-eu", 30.0, 20, 60, eu
        ),  # may not leave the EU or use the batch API
    ]
    return pools, nodes, batches


def score(pools, nodes, res, v):
    """(serving cost $, unserved interactive M tok, unfinished batch M tok, worst shed per outage)."""
    X = res.x
    cost = 0.0
    P = {p.name: p for p in pools}
    for (dn, pn, t), i in v["x"].items():
        adder = next(d for d in nodes if d.name == dn).pools[pn]
        cost += X[i] * (P[pn].price + adder) * M_PER_UNIT
    for (jn, pn, t), i in v["y"].items():
        cost += X[i] * P[pn].price * M_PER_UNIT
    unserved = sum(X[i] for i in v["u"].values()) * M_PER_UNIT
    unfinished = sum(X[i] for i in v["z"].values())
    worst = {}
    for (k, dn, t), i in v["shed"].items():
        worst[k] = max(worst.get(k, 0.0), X[i])
    return cost, unserved, unfinished, worst


def summarize(label, pools, nodes, batches, T, res, v):
    X = res.x
    cost, unserved, unfinished, worst = score(pools, nodes, res, v)
    print(f"\n== {label}")
    print(
        f"   energy cost ${cost:,.0f}/day   unserved interactive {unserved:.2f} M tok   batch unfinished {unfinished:.2f} M tok"
    )
    by_pool = {p.name: 0.0 for p in pools}
    for (dn, pn, t), i in v["x"].items():
        by_pool[pn] += X[i] * M_PER_UNIT
    for (jn, pn, t), i in v["y"].items():
        by_pool[pn] += X[i] * M_PER_UNIT
    print(
        "   tokens by pool (M): "
        + ", ".join(f"{n} {q:,.0f}" for n, q in by_pool.items())
    )
    if worst:
        print(
            "   worst post-contingency shed (k tok/min): "
            + ", ".join(f"{k} {w:,.0f}" for k, w in worst.items())
        )
    return cost, by_pool, worst


def run_toy():
    T = 96
    pools, nodes, batches = toy(T)

    lp, v = build(pools, nodes, batches, T, secure=False)
    res_ed = lp.solve()
    cost_ed, _, _ = summarize(
        "A. economic dispatch (cheapest, no security)",
        pools,
        nodes,
        batches,
        T,
        res_ed,
        v,
    )
    plan = {key: res_ed.x[i] for key, i in {**v["x"], **v["y"]}.items()}
    prices = {
        tag[1:]: m / M_PER_UNIT
        for tag, m in zip(lp.tags["eq"], res_ed.eqlin.marginals)
        if tag[0] == "price"
    }
    capdual = {}
    for tag, m in zip(lp.tags["ub"], res_ed.ineqlin.marginals):
        if tag[0] == "cap":
            capdual[tag[1]] = capdual.get(tag[1], 0.0) - m
    print(
        "   token price $/M at chat/us by hour: "
        + " ".join(f"{prices['chat/us', h * 4]:.1f}" for h in range(0, 24, 2))
    )
    print(
        "   value of +1 k tok/min of capacity for the day ($): "
        + ", ".join(f"{n} {d:,.2f}" for n, d in capdual.items() if d > 1e-6)
    )

    lp, v = build(pools, nodes, batches, T, secure=True, fix=plan)
    res = lp.solve()
    _, _, worst_ed = summarize(
        "A'. the same plan, tested against every single-group outage",
        pools,
        nodes,
        batches,
        T,
        res,
        v,
    )

    lp, v = build(pools, nodes, batches, T, secure=True)
    res_sc = lp.solve()
    cost_sc, _, worst_sc = summarize(
        "B. security-constrained dispatch (survives any single group)",
        pools,
        nodes,
        batches,
        T,
        res_sc,
        v,
    )

    pools_q, nodes_q, batches_q = toy(T, uplift=1.15)
    lp, v = build(pools_q, nodes_q, batches_q, T, secure=True)
    res_q = lp.solve()
    cost_q, _, worst_q = summarize(
        "C. as B, planned against demand 15% above forecast",
        pools_q,
        nodes_q,
        batches_q,
        T,
        res_q,
        v,
    )

    print(
        f"\ncost of N-1 security: ${cost_sc - cost_ed:,.0f}/day (+{100 * (cost_sc - cost_ed) / cost_ed:.1f}%)"
    )
    assert max(worst_ed.values()) > 1.0, (
        "the unsecured plan should shed load in some outage"
    )
    assert max(worst_sc.values()) < 1e-6, (
        "the secured plan must shed nothing in any single outage"
    )
    assert cost_sc >= cost_ed - 1e-6
    print(
        "checks passed: unsecured plan sheds load under an outage; secured plan sheds none; security costs >= 0"
    )


def run_replay(pools, nodes, batches, T, win: float):
    def total(cost, unserved, unfinished):
        return cost + VOLL * unserved + BATCH_MISS * unfinished

    lp, v = build(pools, nodes, batches, T, secure=True)
    cost, unserved, unfinished, worst = score(pools, nodes, lp.solve(), v)
    planner_cost, planner_shed = total(cost, unserved, unfinished), max(worst.values())
    print(f"{'plan':<24}{'cost $/day':>12}{'unserved M tok':>16}{'worst outage shed k tok/min':>30}")
    print(f"{'planner (any one loss)':<24}{planner_cost:>12,.0f}{unserved:>16.2f}{planner_shed:>30,.0f}")

    best = None  # cheapest baseline that protects traffic as well as the planner
    for h in (0.0, 0.1, 0.2, 0.3, 0.4, 0.5):
        derated = [replace(p, cap=p.cap * (1 - h)) for p in pools]
        lp, v = build(derated, nodes, batches, T, secure=False)
        res = lp.solve()
        cost, unserved, unfinished, _ = score(pools, nodes, res, v)
        plan = {key: res.x[i] for key, i in {**v["x"], **v["y"]}.items()}
        lp, v = build(pools, nodes, batches, T, secure=True, fix=plan)  # outages hit the full pools
        shed = max(score(pools, nodes, lp.solve(), v)[3].values())
        c = total(cost, unserved, unfinished)
        print(f"{f'baseline, {h:.0%} headroom':<24}{c:>12,.0f}{unserved:>16.2f}{shed:>30,.0f}")
        if shed <= planner_shed + 1.0 and (best is None or c < best):
            best = c

    if best is None:
        print("\nverdict: PLANNER WINS. No headroom level protects traffic as well as the planner.")
    elif planner_cost <= (1 - win) * best:
        print(f"\nverdict: PLANNER WINS. {1 - planner_cost / best:.0%} cheaper than the cheapest equally safe baseline.")
    else:
        print(f"\nverdict: BASELINE HOLDS, drop the planner. Its edge is {1 - planner_cost / best:.0%}, below the {win:.0%} bar.")


def load(path: str):
    with open(path) as f:
        s = json.load(f)
    pools = [Pool(**p) for p in s["pools"]]
    nodes = [Node(**n) for n in s["nodes"]]
    batches = [Batch(**b) for b in s.get("batches", [])]
    names = {p.name for p in pools}
    for n in nodes:
        assert len(n.demand) == s["T"], f"{n.name}: demand needs {s['T']} steps"
        assert set(n.pools) <= names, f"{n.name}: unknown pool"
    for b in batches:
        assert set(b.pools) <= names and 0 <= b.start < b.end <= s["T"], b.name
    return pools, nodes, batches, s["T"]


def run_scale(n_pools: int, n_nodes: int, n_groups: int, T: int, arcs_per_node: int):
    rng = random.Random(7)
    pools = [
        Pool(
            f"p{i}",
            rng.uniform(100, 800),
            rng.choice([0.0, 0.3, 9.0, 11.0, 13.0]),
            f"g{i % n_groups}",
            "z",
            phi=rng.choice([math.inf, 0.5]),
            rho=40,
        )
        for i in range(n_pools)
    ]
    nodes = []
    for d in range(n_nodes):
        ps = rng.sample(pools, arcs_per_node)
        cap_share = sum(p.cap for p in ps) / (n_nodes * arcs_per_node / n_pools)
        nodes.append(
            Node(
                f"d{d}",
                "z",
                diurnal(T, 0.1 * cap_share, 0.35 * cap_share, rng.uniform(8, 18)),
                {p.name: 0.0 for p in ps},
            )
        )
    t0 = time.perf_counter()
    lp, _ = build(pools, nodes, [], T, secure=True)
    t1 = time.perf_counter()
    res = lp.solve()
    t2 = time.perf_counter()
    print(
        f"scale: {n_pools} pools x {n_nodes} nodes x {n_groups} contingencies x {T} steps -> "
        f"{len(lp.c):,} variables, {len(lp.rows['eq'][3]) + len(lp.rows['ub'][3]):,} constraints; "
        f"build {t1 - t0:.1f}s, solve {t2 - t1:.1f}s, objective {res.fun:,.0f}"
    )


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--scale", action="store_true", help="time larger random instances")
    ap.add_argument("--replay", action="store_true", help="kill test: planner vs headroom baseline")
    ap.add_argument("--scenario", help="JSON scenario for --replay (default: built-in toy)")
    ap.add_argument("--win", type=float, default=0.10, help="edge the planner must show")
    ap.add_argument("--dump-scenario", action="store_true", help="print the toy scenario as JSON")
    args = ap.parse_args()
    if args.dump_scenario:
        p, n, b = toy()
        print(json.dumps({"T": 96, "pools": [asdict(i) for i in p], "nodes": [asdict(i) for i in n], "batches": [asdict(i) for i in b]}))
    elif args.replay:
        if args.scenario:
            run_replay(*load(args.scenario), args.win)
        else:
            print("TOY scenario: this shows the test runs. It is not evidence either way.\n")
            run_replay(*toy(), 96, args.win)
    else:
        run_toy()
    if args.scale:
        run_scale(40, 20, 6, 24, 6)
        run_scale(120, 60, 10, 24, 8)
        run_scale(300, 150, 12, 12, 8)
