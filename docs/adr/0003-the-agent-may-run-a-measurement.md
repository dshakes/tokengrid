# ADR 0003: the agent may run a measurement

Status: accepted, 2026-12-30. Extends ADR 0002.

## Context

A model with no capacity curve cannot be sized, so the agent could only name it
in `measure_next` and wait for a person to run the load test. That is the main
place a goal stalls. Letting the agent start the test means a model can cause a
program to run and put load on a serving model, which is a new trust boundary.

## Decision

`operate --measure-cmd <program>` gives the agent one more tool,
`measure_capacity(model, gpu_type)`. Code decides whether each call runs:

- Off unless the engineer names the program. The agent cannot choose or change it.
- The program is run directly with two arguments. There is no shell.
- The two arguments must be a model and GPU type pair already present in the
  metrics, so the agent cannot pass text of its own.
- Once per run, never after a rollback or failure, and a dry run without `--approve`.
- The output must parse as a capacity curve for that same pair, or it is discarded.
- The curve is saved to `--curves` and used from the next run. The test's time
  window is dropped from later cycles so the test is not read as demand.

It also gets `get_setup_checks`, the same checks as `tokengrid doctor`, read-only.

## Consequences

- With `--every`, a goal can go from "unmeasured" to sized without a person.
- The load test is the engineer's program and runs with the operator's own
  permissions. Tokengrid does not sandbox it.
- The test blocks the run for its duration, and one per run bounds the load.
- In the cluster the image has no load-test tool, so this is a command-line
  feature until a measurement Job exists.
