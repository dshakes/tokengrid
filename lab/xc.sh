#!/bin/sh
# Two clusters: place one model across them by measured cost per token, then move it.
# Needs the east lab (lab/up.sh) and uv. Takes about 35 minutes.
#   lab/xc.sh up     a second kind cluster ("west", four simulated L4), model lab/xc in
#                    both, and an east gateway splitting its traffic 50/50
#   lab/xc.sh run    measure both copies, place, apply west, shift traffic, apply east
#   lab/xc.sh dynamo install the real NVIDIA Dynamo operator in west, run a graph on its
#                    GPU-free mocker engine, and scale one service through Tokengrid
#   lab/xc.sh down   delete the west cluster and the east half
set -eu
cd "$(dirname "$0")"
EAST="$PWD/.kubeconfig"; WEST="$PWD/.kubeconfig-west"
BIN="${BIN:-../target/release/tokengrid}"
FAKE_GPU=0.2.1
DYNAMO=1.4.2
ke() { KUBECONFIG="$EAST" kubectl "$@"; }
kw() { KUBECONFIG="$WEST" kubectl "$@"; }

case "${1:-}" in
down)
  ke delete -f xc/east.yaml --ignore-not-found
  exec kind delete cluster --name decision-lab-west ;;
up)
  kind get clusters | grep -qx decision-lab-west ||
    kind create cluster --name decision-lab-west --config xc/kind-west.yaml --kubeconfig "$WEST"
  KUBECONFIG="$WEST" helm upgrade -i gpu-operator oci://ghcr.io/run-ai/fake-gpu-operator/fake-gpu-operator \
    --namespace gpu-operator --create-namespace --version "$FAKE_GPU" -f xc/gpu-west.yaml
  kw apply -f prometheus.yaml -f xc/west.yaml
  # Both clusters' nodes share one Docker network, so east pods reach this address.
  NODE=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' decision-lab-west-worker)
  sed "s/WEST_NODE/$NODE/" xc/east.yaml | ke apply -f -
  kw -n lab rollout status deploy/prometheus deploy/xc --timeout=5m
  for d in xc xgw xc-load; do ke -n lab rollout status "deploy/$d" --timeout=5m; done
  echo "$(date +%s)" > .cache/xc-up
  echo "Two clusters are up. Next: lab/xc.sh run" ;;
run)
  mkdir -p .cache/xc/curves
  kw -n lab port-forward deploy/prometheus 19091:9090 >/dev/null 2>&1 &
  PF=$!; trap 'kill $PF 2>/dev/null' EXIT
  # One capacity curve per copy: the same model is a different speed on each GPU.
  # MEASURED=1 reuses the curves from an earlier run.
  if [ -z "${MEASURED:-}" ]; then
    ./sweep.sh xc xc-east
    LAB_KUBECONFIG="$WEST" ./sweep.sh xc xc-west
    $BIN curve --model lab/xc --gpu-type NVIDIA-L40S .cache/sweep/xc-east > .cache/xc/curves/east.json
    $BIN curve --model lab/xc --gpu-type NVIDIA-L4 .cache/sweep/xc-west > .cache/xc/curves/west.json
    echo "curves measured; waiting 13 minutes for demand without the measurement in it"
    sleep 780
  fi
  cat > .cache/xc/prices.json <<'P'
{"NVIDIA-L40S":{"reserved_hourly":0.8,"on_demand_hourly":1.9},"NVIDIA-L4":{"reserved_hourly":0.3,"on_demand_hourly":0.7}}
P
  rm -f .cache/xc/journal.jsonl
  $BIN --curves .cache/xc/curves place --url east=http://127.0.0.1:19090 --url west=http://127.0.0.1:19091 \
    --hours 0.2 --prices .cache/xc/prices.json --out .cache/xc/plans > .cache/xc/place.json
  # The plan decides which cluster wins: the test only requires that one does, and follows it.
  # Plans are cut down to lab/xc so this test leaves the labs' other models alone.
  set -- $(python3 -c '
import json
p = json.load(open(".cache/xc/place.json"))
w = p["weights"]["lab/xc"]
assert sorted(w.values()) == [0, 100], f"expected all of lab/xc in one cluster: {w}"
for c in ("east", "west"):
    plan = json.load(open(f".cache/xc/plans/{c}.json"))
    plan["changes"] = [x for x in plan["changes"] if x["model"] == "lab/xc"]
    json.dump(plan, open(f".cache/xc/plans/{c}.json", "w"), indent=1)
print("west east" if w["west"] else "east west")')
  TO=$1; FROM=$2
  cfg() { [ "$1" = east ] && echo "$EAST" || echo "$WEST"; }
  prom() { [ "$1" = east ] && echo http://127.0.0.1:19090 || echo http://127.0.0.1:19091; }
  served() { curl -s "$(prom "$1")/api/v1/query" --data-urlencode \
    'query=sum(increase(vllm:request_success_total{model_name="lab/xc"}[1m]))' |
    python3 -c 'import json,sys; r=json.load(sys.stdin)["data"]["result"]; print(round(float(r[0]["value"][1])) if r else 0)'; }
  echo "before: requests in the last minute east=$(served east) west=$(served west); the plan moves lab/xc to $TO"
  # Order across clusters: grow where traffic is going, move the traffic, then shrink behind it.
  KUBECONFIG="$(cfg "$TO")" $BIN apply ".cache/xc/plans/$TO.json" --namespace lab --prom "$(prom "$TO")" \
    --settle 60 --approve --journal .cache/xc/journal.jsonl > ".cache/xc/apply-$TO.json"
  KUBECONFIG="$EAST" $BIN set "gateway/xgw/$TO=100" "gateway/xgw/$FROM=0" --namespace lab --prom http://127.0.0.1:19090 \
    --settle 60 --approve --journal .cache/xc/journal.jsonl > .cache/xc/set.json
  KUBECONFIG="$(cfg "$FROM")" $BIN apply ".cache/xc/plans/$FROM.json" --namespace lab --prom "$(prom "$FROM")" \
    --settle 60 --approve --journal .cache/xc/journal.jsonl > ".cache/xc/apply-$FROM.json"
  sleep 75
  T=$(served "$TO"); F=$(served "$FROM")
  echo "after: requests in the last minute $TO=$T $FROM=$F; replicas east=$(ke -n lab get deploy xc -o jsonpath='{.spec.replicas}') west=$(kw -n lab get deploy xc -o jsonpath='{.spec.replicas}')"
  [ "$T" -gt 0 ] && [ "$F" = 0 ] || { echo "traffic did not move to the $TO cluster" >&2; exit 1; }
  $BIN journal .cache/xc/journal.jsonl
  echo "two-cluster e2e ok" ;;
dynamo)
  KUBECONFIG="$WEST" helm upgrade -i dynamo-platform "https://helm.ngc.nvidia.com/nvidia/ai-dynamo/charts/dynamo-platform-$DYNAMO.tgz" \
    --namespace dynamo-system --create-namespace --wait --timeout=10m >/dev/null
  kw apply -f xc/dynamo.yaml
  n=0
  until [ "$(kw -n lab get pods -l nvidia.com/dynamo-graph-deployment-name=mocker --no-headers 2>/dev/null | grep -c '1/1')" -ge 2 ]; do
    n=$((n + 1)); [ "$n" -lt 60 ] || { echo "the Dynamo graph never became ready" >&2; exit 1; }
    sleep 10
  done
  kw -n lab port-forward deploy/prometheus 19091:9090 >/dev/null 2>&1 &
  PF=$!; trap 'kill $PF 2>/dev/null' EXIT
  sleep 3
  KUBECONFIG="$WEST" $BIN set dgd/mocker/decode=2 --namespace lab --prom http://127.0.0.1:19091 --settle 45 --approve > .cache/xc-dynamo.json
  grep -q '"verified"' .cache/xc-dynamo.json || { echo "the change to the Dynamo graph was not verified" >&2; exit 1; }
  # The operator, not Tokengrid, must have started the second worker.
  n=0
  until [ "$(kw -n lab get pods -l nvidia.com/dynamo-graph-deployment-name=mocker --no-headers | grep -c '1/1')" -ge 3 ]; do
    n=$((n + 1)); [ "$n" -lt 30 ] || { echo "the Dynamo operator did not start a second worker" >&2; exit 1; }
    sleep 5
  done
  KUBECONFIG="$WEST" $BIN set dgd/mocker/decode=1 --namespace lab --prom http://127.0.0.1:19091 --settle 20 --approve >/dev/null
  echo "dynamo e2e ok" ;;
*) sed -n 2,10p "$0"; exit 1 ;;
esac
