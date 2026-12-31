# ADR 0008: the journal may be replicated

Status: accepted, 2026-12-30.

## Context

The journal is a file on one pod's disk. It is lost with the pod, and two
writers would fork its hash chain.

## Decision

`--journal nats://host:4222/<stream>` (or `tls://`) keeps the journal in NATS
JetStream instead. A path behaves as before, and stays the default.

- One message per entry on `<stream>.entries`. The payload is the same line the
  file would hold, so one verification serves both.
- One chain across writers: a writer reads the last message, links to it, and
  publishes with `Nats-Expected-Last-Subject-Sequence`. When another writer got
  there first the server refuses; the writer reads again, links again and
  retries, at most 16 times, then fails the append. It never forks.
- The whole chain is verified when a process first opens the journal; each
  append after that checks the entry it links to.
- A missing stream is created: file storage, limits retention with no limits,
  discard new, `deny_delete`, `deny_purge`, and `--journal-replicas` copies
  (default 1; use 3 in production). An existing stream with other settings is
  reported and left as it is. `tokengrid journal` creates nothing.
- Credentials: `NATS_CREDS` (a file), `NATS_TOKEN`, or userinfo in the URL.
  Userinfo is removed from every message.
- Connecting, each request and each acknowledgement have timeouts. A failed read
  is asked once more, since a server restarting makes the stream elect a leader; a
  publish that timed out is never sent again. A failed append is an error.

Act and record keep their order: **a change is made first and recorded after**,
once it has settled and been checked. A record that fails ends that step with an
error and the change is not printed as done, but it stays in the cluster,
unrecorded. Only the `run --agent` proposal is recorded before anything changes.

## Consequences

- The record survives the pod, and controllers can share one.
- A NATS outage does not stop a change that is about to be made. The one-shot
  commands then fail. `run`'s fast path and `operate-fleet --every` print the
  error and carry on, and can change more that goes unrecorded. Refusing to act
  while the journal is away would be a separate decision.
- An append that timed out may still arrive later: the journal can hold an entry
  that was reported as failed, never one that forks.
- `deny_delete` and `deny_purge` do not stop someone who may delete the stream.
  Restrict that with NATS account permissions.
- Three replicas survive one server. The servers flush to disk on an interval,
  so losing all of them at once can lose recent entries.
- An entry larger than the server's `max_payload` (1 MB by default) is refused;
  long agent transcripts may need it raised.
- Opening the journal reads all of it, one request per entry, so start-up grows
  with its length. No consumer is used: one can be placed on a server that is
  down, and then nothing can be read.
