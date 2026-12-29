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
