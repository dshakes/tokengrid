#!/bin/sh
# The replicated journal (ADR 0008) on a three-server NATS JetStream in the lab.
# One controller cycle records into it, one server is deleted, a second cycle records,
# and the whole chain is read back. The cycles only propose: nothing is scaled.
# Needs `lab/up.sh` a few minutes old (the idle tail models are what gets proposed) and
# `cargo build --release`. `lab/journal.sh down` removes NATS and its volumes.
set -eu
cd "$(dirname "$0")"
export KUBECONFIG="$PWD/.kubeconfig"
BIN="${BIN:-../target/release/tokengrid}"
unset NATS_CREDS NATS_TOKEN
if [ "${1:-}" = down ]; then
  kubectl -n lab delete -f nats.yaml --ignore-not-found >/dev/null
  kubectl -n lab delete pvc data-nats-0 data-nats-1 data-nats-2 --ignore-not-found >/dev/null
  echo "nats removed"; exit 0
fi
OUT=.cache/journal; mkdir -p "$OUT" .cache/no-curves
kubectl -n lab apply -f nats.yaml >/dev/null
kubectl -n lab rollout status statefulset/nats --timeout=5m

PF=; NF=
trap 'kill $PF $NF 2>/dev/null || true' EXIT
kubectl -n lab port-forward deploy/prometheus 19090:9090 >/dev/null 2>&1 &
PF=$!
forward() { # forward POD
  kubectl -n lab port-forward "pod/$1" 14222:4222 >/dev/null 2>&1 &
  NF=$!
  n=0
  until nc -z 127.0.0.1 14222 2>/dev/null; do
    n=$((n + 1)); [ "$n" -lt 30 ] || { echo "no port-forward to $1" >&2; exit 1; }
    sleep 1
  done
}
# A new stream each time, so the count below is this run's.
J="nats://127.0.0.1:14222/tokengrid-$(date +%s)"
cycle() {
  $BIN --curves .cache/no-curves --journal "$J" --journal-replicas 3 run --once --hours 0.1 \
    --namespace lab --prom http://127.0.0.1:19090 > "$OUT/$1.json"
  grep -q '"dry_run": true' "$OUT/$1.json" || { echo "the cycle had nothing to record: is the lab freshly up and quiet on the tail models?" >&2; exit 1; }
}

forward nats-0
cycle first
$BIN journal "$J" | grep '^1 entries, chain intact'

kill "$NF"; wait "$NF" 2>/dev/null || true
kubectl -n lab delete pod nats-0 --wait=true >/dev/null
echo "nats-0 deleted"
forward nats-1
kubectl -n lab rollout status statefulset/nats --timeout=5m
cycle second
$BIN journal "$J" | tee "$OUT/verify.txt"
grep -q '^2 entries, chain intact' "$OUT/verify.txt"
echo "journal e2e ok"
