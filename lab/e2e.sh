#!/bin/sh
# End-to-end check: the observer, reading the lab's Prometheus, must report the
# layout the lab was built with. Fails on the bug class unit tests cannot see
# (label joins, missing series).
#
# Lab layout: 8 GPUs. 3 hot, 1 mid, 2 never-busy tail models, 2 for batch.
set -eu
cd "$(dirname "$0")/.."
export KUBECONFIG="$PWD/lab/.kubeconfig"
WAIT="${WAIT:-600}"
kubectl -n lab port-forward deploy/prometheus 19090:9090 >/dev/null 2>&1 &
PF=$!; trap 'kill $PF 2>/dev/null' EXIT
mkdir -p lab/.cache
echo "collecting ${WAIT}s of data"; sleep "$WAIT"
cargo run -q --release -- --json prom --url http://127.0.0.1:19090 --hours 1 --ttft 0.25 > lab/.cache/e2e.json
python3 - <<'PY'
import json
r = json.load(open("lab/.cache/e2e.json"))
total = r["gpu_hours"]
share = {k: v / total for k, v in r["hours"].items()}
cold = {m for m, _ in r["cold_models"]}
print({k: round(v, 2) for k, v in share.items()}, sorted(cold))
assert total > 0, "no GPU-hours observed"
assert {"lab/tail-a", "lab/tail-b"} <= cold, f"idle models not reported as cold: {cold}"
assert 0.15 <= share["cold_model"] <= 0.35, share   # 2 of 8 GPUs
assert share["unallocated"] <= 0.40, share          # 2 of 8, plus startup
assert share["working"] + share["light_load"] + share["spare_replica"] >= 0.25, share  # the hot pool, 3 of 8
assert set(r["by_gpu_type"]) == {"NVIDIA-A100-SXM4-40GB", "NVIDIA-L40S"}, r["by_gpu_type"]
print("e2e ok")
PY

# Stage 2 + 3: advise, then apply with rollback and stale-plan handling.
BIN="cargo run -q --release --"
mkdir -p lab/.cache/no-curves
$BIN --advise lab/.cache/no-curves prom --url http://127.0.0.1:19090 --hours 0.25 > lab/.cache/advice.json
replicas() { kubectl -n lab get deploy "$1" -o jsonpath='{.spec.replicas}'; }

# 1. An impossible latency target must roll the first change back and stop.
$BIN apply lab/.cache/advice.json --namespace lab --prom http://127.0.0.1:19090 \
  --ttft 0.001 --settle 60 --approve > lab/.cache/apply-rollback.json && { echo "expected a failed apply" >&2; exit 1; }
[ "$(replicas tail-a)" = 1 ] && [ "$(replicas tail-b)" = 1 ] || { echo "rollback did not restore replicas" >&2; exit 1; }
grep -q '"event": "rolled_back"' lab/.cache/apply-rollback.json

# 2. Same plan again: tail-a's pod was replaced by the rollback, so that entry is
#    stale and skipped; tail-b is idle and goes to zero.
$BIN apply lab/.cache/advice.json --namespace lab --prom http://127.0.0.1:19090 \
  --ttft 1.0 --settle 60 --approve > lab/.cache/apply.json
grep -q '"lab/tail-a"' lab/.cache/apply.json   # reported as stale
[ "$(replicas tail-a)" = 1 ] && [ "$(replicas tail-b)" = 0 ] || { echo "apply left unexpected replicas" >&2; exit 1; }
echo "apply e2e ok"
