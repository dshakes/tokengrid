# ADR 0001: a decision plane, not a data plane

Status: accepted, 2026-12-29

## Context

Research on 2026-12-29 found open-source gateways, GPU serving stacks, sharing,
sleep and wake, and batch gateways all exist. Missing across every survey: one
measured model of capacity, quality and cost, and a layer that decides from it
across reserved GPUs and providers. An earlier design that rebuilt the data
plane was dropped as redundant.

## Decision

Build only the decision layer. It never carries a request. It reads telemetry,
keeps a measured model, plans, and acts through adapters to llm-d first, then
Kueue, Dynamo, gateways and providers. Agents propose; deterministic checks
decide. Rust; event-driven; Kubernetes-native.

## Consequences

- A control-plane failure cannot cause a serving outage.
- Value depends on adapters staying current with upstream releases.
- If an upstream ships its own planner, this project drives it or yields.
- No per-request decisions: those stay with the llm-d router and gateways.
