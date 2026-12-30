# ADR 0006: the agent may run a measurement Job

Status: accepted, 2026-12-30.

## Context

The operator agent can ask for a capacity measurement when it cannot size a
model (`measure_capacity`). That ran a program next to the binary
(`--measure-cmd`), which a pod built from a distroless image does not have, so
the in-cluster agent could not measure. Letting it start a load test from inside
the cluster means letting Tokengrid create pods, which it could not do before.

## Decision

`operate --measure-job FILE` runs the engineer's `batch/v1` Job in the agent's
namespace and reads the capacity curve from its pod's log.

- The Job is the engineer's file. The agent cannot change it. It supplies only a
  model and GPU type, which must be a pair the metrics already show, and they
  reach the Job as two environment values (`TOKENGRID_MODEL`,
  `TOKENGRID_GPU_TYPE`), never as text spliced into the manifest.
- The limits of `--measure-cmd` hold: one measurement per run, only with
  `--approve`, and the test's window is kept out of demand.
- The Job gets a fresh name, up to 30 minutes, and is deleted afterwards.
- `--curves-configmap NAME` saves the curve in a ConfigMap, because the pod
  mounts its curves read-only and its own disk does not outlive it.
- The chart grants `create, get, delete` on Jobs and `get` on pod logs only when
  `measure.jobConfigMap` is set.

## Consequences

- An agent running in the cluster can close its own gap: find a model it cannot
  size, measure it, and use the curve from the next run.
- With this on, Tokengrid's service account can create Jobs in its namespace.
  Anyone who can edit the Job's ConfigMap decides what runs. Off by default.
- A load test adds real load to a live model. It is the engineer's Job that sets
  how much.
- The fleet agent (`operate-fleet`) does not measure.
