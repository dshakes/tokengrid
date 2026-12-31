#!/bin/sh
# End-to-end check: the observer, reading the lab's Prometheus, must report the
# layout the lab was built with. Fails on the bug class unit tests cannot see
# (label joins, missing series).
#
# Lab layout: 8 GPUs. 3 hot, 1 mid, 2 never-busy tail models, 2 for batch.
# Plus a LiteLLM gateway in front of two stand-in providers (no GPUs).
set -eu
cd "$(dirname "$0")/.."
export KUBECONFIG="$PWD/lab/.kubeconfig"
WAIT="${WAIT:-600}"
# Most steps write to a file and check it quietly: on failure, show the newest one.
kubectl -n lab port-forward deploy/prometheus 19090:9090 >/dev/null 2>&1 &
PF=$!
trap 'c=$?; kill $PF 2>/dev/null; [ "$c" = 0 ] || { f=$(ls -t lab/.cache/*.json lab/.cache/*.txt lab/.cache/*.jsonl 2>/dev/null | head -1); echo "e2e.sh failed (exit $c); newest output: $f" >&2; tail -c 2500 "$f" >&2; }' EXIT
mkdir -p lab/.cache
# lab/tail-a gets a burst every 20 minutes, the first 20 minutes after the load generator
# starts, and the plan below must be made before it. So: build now (not after the wait),
# start the load generator afresh, and read at minute 16. On a slow runner the build used
# to push the plan past the burst, and the plan then left tail-a out.
cargo build -q --release --locked
kubectl -n lab rollout restart deploy/loadgen > /dev/null
kubectl -n lab rollout status deploy/loadgen --timeout=180s > /dev/null
T0=$(date +%s)
# Count only steps in which the load generator was already running: wait until the hot
# model is serving, then one full five-minute lookback, before the window that is read.
n=0
until curl -sf http://127.0.0.1:19090/api/v1/query \
    --data-urlencode 'query=sum(rate(vllm:generation_tokens_total{model_name="lab/hot"}[1m])) > 0' | grep -q '"value"'; do
  n=$((n + 1)); [ "$n" -lt 120 ] || { echo "lab/hot never served a token" >&2; exit 1; }
  sleep 5
done
LEFT=$((T0 + 60 + 300 + WAIT - $(date +%s)))
echo "traffic seen; collecting data for ${LEFT}s more"; sleep "$LEFT"
# Onboarding check: everything the tool needs must be reachable in the lab.
cargo run -q --release -- doctor --url http://127.0.0.1:19090 --ttft 1.0 --namespace lab
cargo run -q --release -- --json prom --url http://127.0.0.1:19090 --hours "$(awk "BEGIN { print $WAIT / 3600 }")" --ttft 0.25 > lab/.cache/e2e.json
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
#    The A100 it frees goes to batch through the Kueue quota.
J=lab/.cache/journal.jsonl; rm -f "$J"
$BIN apply lab/.cache/advice.json --namespace lab --prom http://127.0.0.1:19090 \
  --ttft 1.0 --settle 60 --approve --journal "$J" \
  --batch-quota batch/a100=NVIDIA-A100-SXM4-40GB > lab/.cache/apply.json
grep -q '"lab/tail-a"' lab/.cache/apply.json   # reported as stale
[ "$(replicas tail-a)" = 1 ] && [ "$(replicas tail-b)" = 0 ] || { echo "apply left unexpected replicas" >&2; exit 1; }
quota() { kubectl get clusterqueue batch -o jsonpath="{.spec.resourceGroups[0].flavors[?(@.name=='$1')].resources[0].nominalQuota}"; }
[ "$(quota a100)" = 1 ] || { echo "freed A100 was not handed to batch: quota $(quota a100)" >&2; exit 1; }
echo "apply e2e ok"

# Replay must run against live data and give a verdict (exit 4 means it found a regression).
$BIN --advise lab/.cache/no-curves prom --url http://127.0.0.1:19090 --hours 0.25 > lab/.cache/advice-now.json
$BIN --replay lab/.cache/advice-now.json prom --url http://127.0.0.1:19090 --hours 0.25 > lab/.cache/replay.json || [ $? = 4 ]
grep -q '"regressions"' lab/.cache/replay.json

# Stage 4: provider-a is cheaper, so the gateway must send it everything.
prov() { curl -s http://127.0.0.1:19090/api/v1/query --data-urlencode \
  "query=sum(increase(vllm:request_success_total{pod=~\"provider-$1.*\"}[1m]))" |
  python3 -c 'import json,sys; r=json.load(sys.stdin)["data"]["result"]; print(round(float(r[0]["value"][1])) if r else 0)'; }
[ "$(prov a)" -gt 0 ] && [ "$(prov b)" -gt 0 ] || { echo "gateway is not splitting traffic before the change" >&2; exit 1; }
$BIN route lab/routes.json --demand-tpm 2400 --gateway gateway --namespace lab \
  --prom http://127.0.0.1:19090 --settle 75 --approve --journal "$J" > lab/.cache/route.json
sleep 75
[ "$(prov a)" -gt 0 ] && [ "$(prov b)" = 0 ] || { echo "route not applied: a=$(prov a) b=$(prov b)" >&2; exit 1; }
$BIN journal "$J" | grep -q '^2 entries, chain intact'
echo "gateway e2e ok"

# Agents: the MCP server must list its two read-only tools.
(printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"e2e","version":"0"}}}' \
  '{"jsonrpc":"2.0","method":"notifications/initialized"}' '{"jsonrpc":"2.0","id":2,"method":"tools/list"}'; sleep 5) |
  $BIN mcp --url http://127.0.0.1:19090 > lab/.cache/mcp.jsonl
grep -q '"fleet_report"' lab/.cache/mcp.jsonl && grep -q '"replica_advice"' lab/.cache/mcp.jsonl
echo "mcp e2e ok"

# Router and Dynamo targets: one scorer weight in the llm-d endpoint picker, one service in a
# DynamoGraphDeployment (a stand-in type here; `lab/xc.sh dynamo` runs the real operator).
$BIN set dgd/vllm/decode=2 epp/hot-epp/prefix-cache-scorer=4 --namespace lab \
  --prom http://127.0.0.1:19090 --settle 30 --approve > lab/.cache/set.json
[ "$(kubectl -n lab get dynamographdeployment vllm -o jsonpath='{.spec.services.decode.replicas}')" = 2 ] ||
  { echo "Dynamo service was not scaled" >&2; exit 1; }
kubectl -n lab get configmap hot-epp -o jsonpath='{.data.default-plugins\.yaml}' |
  grep -A1 'pluginRef: prefix-cache-scorer' | grep -q 'weight: 4' || { echo "scorer weight was not set" >&2; exit 1; }
kubectl -n lab rollout status deploy/hot-epp --timeout=120s > /dev/null
echo "router and dynamo e2e ok"

# Forecast backtest gives a verdict (exit 4: demand arrived that the forecast did not size for).
$BIN --advise lab/.cache/no-curves --forecast-mins 5 --season-mins 20 --backtest prom \
  --url http://127.0.0.1:19090 --hours 0.5 > lab/.cache/backtest.json || [ $? = 4 ]
grep -q '"regressions"' lab/.cache/backtest.json

# Guided start finds the lab's models; placement writes one plan per cluster name.
$BIN start --url http://127.0.0.1:19090 --namespace lab < /dev/null > lab/.cache/start.txt
grep -q 'lab/hot' lab/.cache/start.txt
$BIN place --url east=http://127.0.0.1:19090 --url west=http://127.0.0.1:19090 \
  --prices lab/prices.example.json --out lab/.cache/plans > /dev/null
[ -s lab/.cache/plans/east.json ] && [ -s lab/.cache/plans/west.json ]
echo "forecast, start and place e2e ok"

# Wake: a slept model with demand is planned back up, even while the metrics still show it
# holding its GPU (they lag the cluster by a step or two).
$BIN set mid=0 --namespace lab --prom http://127.0.0.1:19090 --settle 5 --approve > /dev/null
$BIN --curves lab/.cache/no-curves run --once --hours 0.25 --max-changes 9 --namespace lab \
  --prom http://127.0.0.1:19090 > lab/.cache/wake.json
python3 -c 'import json,sys; s=[x for x in json.load(open("lab/.cache/wake.json"))["steps"] if x["target"]=="mid"]; sys.exit(0 if s and s[0]["from"]==0 and s[0]["to"]>=1 else "no wake planned for the slept model")'
$BIN set mid=1 --namespace lab --prom http://127.0.0.1:19090 --settle 20 --approve > /dev/null
echo "wake e2e ok"

# Stay asleep: a slept model with no demand is not planned back up from metrics that
# predate its sleep.
$BIN set tail-b=0 --namespace lab --prom http://127.0.0.1:19090 --settle 5 --approve > /dev/null
$BIN --curves lab/.cache/no-curves run --once --hours 0.25 --max-changes 9 --namespace lab \
  --prom http://127.0.0.1:19090 > lab/.cache/asleep.json
! grep -q '"target": "tail-b"' lab/.cache/asleep.json
# tail-b stays asleep: its A100 went to batch above, and a wake with no free GPU is
# rolled back ("only 0 of 1 replicas became ready"), which is the right answer.
echo "stay-asleep e2e ok"
