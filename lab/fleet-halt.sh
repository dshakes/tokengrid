#!/bin/sh
# Fleet halt, live: one agent run over both lab clusters where the first change cannot
# succeed. Prices make the west cluster the cheaper place for lab/xc, so the plan grows
# west first; west's nodes are cordoned, so that replica never becomes ready.
# Passes only if that change is rolled back and nothing else changes in either cluster:
# the gateway weights and the east replicas stay as they were. Calls the Claude API.
# Needs `lab/xc.sh up` and `lab/xc.sh run` done, and port-forwards on 19090 (east), 19091 (west).
set -eu
cd "$(dirname "$0")"
BIN="${BIN:-../target/release/tokengrid}"
OUT=.cache/fleet-halt; mkdir -p "$OUT"; rm -f "$OUT/journal.jsonl"
E="kubectl --kubeconfig $PWD/.kubeconfig -n lab"; W="kubectl --kubeconfig $PWD/.kubeconfig-west"
state() { echo "east=$($E get deploy xc -o jsonpath='{.spec.replicas}') west=$($W -n lab get deploy xc -o jsonpath='{.spec.replicas}') weights=$($E get cm xgw -o jsonpath='{.data.config\.yaml}' | python3 -c "import json,sys; print(','.join(str(m['litellm_params']['weight']) for m in json.load(sys.stdin)['model_list']))")"; }
echo '{"NVIDIA-L40S":{"reserved_hourly":0.8,"on_demand_hourly":1.9},"NVIDIA-L4":{"reserved_hourly":0.01,"on_demand_hourly":0.02}}' > "$OUT/prices.json"
BEFORE=$(state); echo "before: $BEFORE"
NODES=$($W get nodes -o name)
trap '$W uncordon $NODES >/dev/null' EXIT
$W cordon $NODES >/dev/null
$BIN --curves .cache/xc/curves --journal "$OUT/journal.jsonl" operate-fleet \
  "Serve lab/xc where a token is cheapest. Touch only lab/xc and its gateway weights. Apply the plan's steps in order." \
  --cluster "east=$PWD/.kubeconfig,http://127.0.0.1:19090" --cluster "west=$PWD/.kubeconfig-west,http://127.0.0.1:19091" \
  --namespace lab --hours "${HOURS:-2}" --prices "$OUT/prices.json" --gateway east:xgw=lab/xc --settle 20 --approve \
  > "$OUT/run.json" 2> "$OUT/run.err" && CODE=0 || CODE=$?
python3 - "$OUT/run.json" <<'PY'
import json, sys
op = json.load(open(sys.argv[1]))["operate"]
for c in op["changes"]:
    print(c["step"]["target"], c["step"]["from"], "->", c["step"]["to"], c["outcome"])
assert op["changes"] and op["changes"][0]["outcome"] == "rolled_back", "the first change was not rolled back"
assert len(op["changes"]) == 1, "a change was applied after the rollback"
PY
AFTER=$(state); echo "after:  $AFTER"
[ "$BEFORE" = "$AFTER" ] || { echo "state changed after a rolled-back first step" >&2; exit 1; }
[ "$CODE" = 2 ] || { echo "expected exit 2 after a rollback, got $CODE" >&2; exit 1; }
echo "fleet halt e2e ok"
