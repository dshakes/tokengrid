# ADR 0002: the agent acts, only through a gate

Status: accepted, 2026-12-30. Narrows "agents propose; deterministic checks decide" in ADR 0001.

## Context

The first agent had read-only tools and returned one number (headroom). Code did
the rest. That was safe and barely agentic: it could not pursue a goal, order
its own changes, look at a result, or stop early.

## Decision

`tokengrid operate "<goal>"` gives the agent one write tool, `apply_change`,
and code decides whether each call is allowed:

1. The change must be a step from the agent's latest `plan_changes`, which the
   planner computes and which is refused when, replayed against the observed
   window, it serves demand worse than today's layout; or a value inside a range the engineer passed with `--allow`.
2. At most `--max-changes` per run.
3. Every change runs through the existing apply path: stale check, apply,
   verify against the latency target, roll back on a miss.
4. After one rollback the agent gets no more changes in that run; in continuous
   mode (`--every`) it drops to dry runs until a human restarts it.
5. Without `--approve`, every change is a dry run.

The agent holds no cluster credentials and never names an arbitrary resource:
it picks among targets that code listed. Cluster text reaches it only as tool
output, and the prompt marks it as data.

## Consequences

- New trust boundary: model output now selects writes. The gate, not the
  prompt, is what bounds it; the gate is unit-tested with a scripted model.
- The agent chooses order, timing and when to stop, so two runs on the same
  evidence can differ. The journal records each run's full transcript.
- A failed apply or failed rollback counts as a rollback: changes stop.
- In-cluster, the controller's RBAC (deploy/tokengrid.yaml) is the outer
  bound: it cannot delete, create pods, or read secrets. Kubernetes cannot
  scope `update` to the objects the gate names, so that bound is every
  ConfigMap in the namespace and, with the Kueue role, every ClusterQueue.
  Remove the rules for adapters you do not use.
- `run --agent` (propose one headroom) stays for those who want less.
