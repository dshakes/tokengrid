#!/bin/sh
# The agent's measurement as a Job in the cluster (ADR 0006): the agent finds lab/tail-a
# without a capacity curve, runs lab/measure-job.json for it, and the curve lands in a
# ConfigMap. Passes when that curve is for lab/tail-a and the Job is gone. Calls the Claude API.
# Needs `lab/up.sh`, Prometheus forwarded to 19090, and the image in the cluster:
#   docker build -t $IMAGE .. && kind load docker-image $IMAGE --name decision-lab
set -eu
cd "$(dirname "$0")"
IMAGE="${IMAGE:-ghcr.io/dshakes/tokengrid:dev}"; BIN="${BIN:-../target/release/tokengrid}"
OUT=.cache/measure-job; mkdir -p "$OUT"
K="kubectl --kubeconfig $PWD/.kubeconfig -n lab"
sed "s|ghcr.io/dshakes/tokengrid:dev|$IMAGE|" measure-job.json > "$OUT/job.json"
$K delete configmap tokengrid-measured --ignore-not-found >/dev/null
$K create configmap tokengrid-measured >/dev/null
KUBECONFIG="$PWD/.kubeconfig" $BIN --curves .cache/curves --journal "$OUT/journal.jsonl" \
  operate "lab/tail-a has no capacity curve: measure it. Change nothing." \
  --measure-job "$OUT/job.json" --curves-configmap tokengrid-measured --max-changes 0 \
  --namespace lab --prom http://127.0.0.1:19090 --approve > "$OUT/run.json" 2> "$OUT/run.err" || true
$K get configmap tokengrid-measured -o json | python3 -c '
import json, sys
data = json.load(sys.stdin).get("data") or {}
assert len(data) == 1, f"expected one saved curve, found {list(data)}"
(key, body), = data.items()
curve = json.loads(body)
assert curve["model"] == "lab/tail-a", curve["model"]
print(key, "points:", len(curve["points"]), "on", curve["gpu_type"])'
sleep 5
if $K get jobs -o name | grep -q tokengrid-measure; then echo "the measurement Job was left behind" >&2; exit 1; fi
echo "measure job e2e ok"
