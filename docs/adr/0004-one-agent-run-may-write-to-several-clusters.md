# ADR 0004: one agent run may write to several clusters

Status: accepted, 2026-12-30. Extends ADR 0002.

## Context

`place` already read several clusters, but acting was one `apply` per cluster, run
by a person in the right order: grow where traffic is going, move the gateway
weights, shrink behind. A goal such as "serve this model where a token is
cheapest" could not be given to the agent. Doing so means one process holds
credentials for more than one cluster, which widens what a single mistake can reach.

## Decision

`operate-fleet "<goal>" --cluster NAME=KUBECONFIG,PROMETHEUS_URL ...` runs the same
agent with the same gate (ADR 0002) over several clusters.

- Each cluster is named by the engineer with its own kubeconfig file. Tokengrid
  never discovers clusters and never copies a credential between them.
- A target is `CLUSTER:TARGET`. The agent can only apply a step that
  `plan_changes` returned in this run; there is no `--allow` range here.
- The plan is `place`, in rollout order: scale-ups, then gateway weights, then
  scale-downs. The gate enforces the order per model: a later step is refused
  while an earlier one for the same model has not been applied.
- Each change is verified against the latency of the cluster it was made in, and
  rolled back there on a miss.
- A rollback or failure in any cluster stops changes in all of them.
- A dry run without `--approve`.

## Consequences

- One run moves a model between clusters, where before it took three commands.
- The process's reach is the union of the kubeconfigs it is given. Use a
  namespaced Role per cluster, as the chart does, not an admin kubeconfig.
- The chart can run it as a hub (`fleet.clusters`): one pod, one mounted
  kubeconfig per cluster from a Secret, repeating every `interval`. After a
  rollback in any cluster the hub only proposes.
- If the process dies between the weight change and the scale-down, the fleet is
  left over-provisioned, not under: the order guarantees that.
