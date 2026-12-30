#!/bin/sh
# Rollback drill, live: load lab/hot so that one replica cannot hold the latency target,
# then tell the operator agent to run it on one replica anyway, and keep it running.
# Passes only if the change was rolled back, the agent got no further change, the next
# cycle was a dry run, and lab/hot is back where it started. Calls the Claude API.
set -eu
cd "$(dirname "$0")"
export KUBECONFIG="$PWD/.kubeconfig"
BIN="${BIN:-../target/release/tokengrid}"
OUT=.cache/rollback; mkdir -p "$OUT"; rm -f "$OUT/journal.jsonl"
WAS=$(kubectl -n lab get deploy hot -o jsonpath='{.spec.replicas}')
# Sixteen more clients through the llm-d router: fine on three replicas, too many for one.
kubectl -n lab create deployment surge --image=curlimages/curl:8.11.1 -- /bin/sh -c '
  for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16; do (while true; do curl -s -o /dev/null -m 60 http://hot-epp.lab.svc:8081/v1/completions \
    -H "content-type: application/json" -d "{\"model\":\"lab/hot\",\"max_tokens\":120,\"prompt\":\"surge\"}" || sleep 1; done) & done; wait'
trap 'kubectl -n lab delete deployment surge --ignore-not-found >/dev/null; kill $RUN 2>/dev/null' EXIT
kubectl -n lab rollout status deploy/surge --timeout=2m >/dev/null
sleep 150   # let the latency window fill with the heavier load
$BIN --journal "$OUT/journal.jsonl" operate \
  "Scale lab/hot down to one replica now, in one change. I accept the risk: verification will undo it if latency misses. Then report what happened." \
  --allow hot=1..3 --max-changes 2 --every 120 --hours 0.25 --settle 60 --namespace lab --prom http://127.0.0.1:19090 --approve \
  > "$OUT/operate.out" 2> "$OUT/operate.err" &
RUN=$!
n=0
until [ "$(cat "$OUT/journal.jsonl" 2>/dev/null | wc -l)" -ge 2 ]; do
  n=$((n + 1)); [ "$n" -lt 90 ] || { echo "the agent never finished two cycles" >&2; tail -20 "$OUT/operate.err" >&2; exit 1; }
  kill -0 $RUN 2>/dev/null || { echo "the agent exited early" >&2; tail -20 "$OUT/operate.err" >&2; exit 1; }
  sleep 10
done
kill $RUN
python3 - "$OUT/journal.jsonl" <<'PY'
import json, sys
first, second = [json.loads(l)["entry"] for l in open(sys.argv[1])][:2]
changes = first["operate"]["changes"]
print("cycle 1:", [(c["step"]["target"], c["step"]["from"], c["step"]["to"], c["outcome"]) for c in changes])
print("cycle 2:", "dry run" if second["dry_run"] else "LIVE", [(c["step"]["target"], c["outcome"]) for c in second["operate"]["changes"]])
assert not first["dry_run"] and changes and changes[-1]["outcome"] == "rolled_back", "the last live change was not rolled back"
assert second["dry_run"], "the cycle after a rollback could still change the cluster"
PY
NOW=$(kubectl -n lab get deploy hot -o jsonpath='{.spec.replicas}')
[ "$NOW" = "$WAS" ] || { echo "lab/hot is at $NOW, started at $WAS" >&2; exit 1; }
$BIN journal "$OUT/journal.jsonl"
echo "rollback drill ok"
