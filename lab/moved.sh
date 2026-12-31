#!/bin/sh
# A model whose traffic moves away must stop being woken. Same burst model as lab/soak.sh
# (west cluster, one minute of traffic in every 40), with the season learned, not given:
#   1. the model serves alone for HIST seconds, so there is a pattern to learn;
#   2. the controller runs with approval for 55 minutes: it must sleep the model, wake it
#      ahead of a burst, and no request may fail (the learned season at work);
#   3. the traffic is stopped, as if the model had moved to another cluster, and the
#      controller runs two more hours: it may wake the model for at most two more
#      periods, and not at all in the last 45 minutes.
# Needs `lab/xc.sh up` and a release build. Takes about five hours.
set -eu
cd "$(dirname "$0")"
export KUBECONFIG="$PWD/.kubeconfig-west"
BIN="${BIN:-../target/release/tokengrid}"
OUT=.cache/moved; mkdir -p "$OUT" .cache/no-curves; rm -f "$OUT/journal.jsonl"; : > "$OUT/replicas.tsv"
kubectl apply -f xc/burst.yaml >/dev/null
kubectl -n lab scale deploy burst --replicas=1 >/dev/null
kubectl -n lab scale deploy burst-load --replicas=1 >/dev/null
# Five hours on a model that never started prove nothing: the west cluster has four GPUs.
kubectl -n lab rollout status deploy/burst --timeout=180s >/dev/null ||
  { echo "lab/burst did not start; free a GPU in the west cluster (kubectl -n lab scale deploy xc --replicas=3)" >&2; exit 1; }
echo "learning window: ${HIST:=6000}s"; sleep "$HIST"

kubectl -n lab port-forward deploy/prometheus 19093:9090 >/dev/null 2>&1 &
PF=$!
$BIN --curves .cache/no-curves --forecast-mins 5 --journal "$OUT/journal.jsonl" \
  run --hours 2 --interval 60 --settle 30 --namespace lab --prom http://127.0.0.1:19093 --approve \
  > "$OUT/run.out" 2> "$OUT/run.err" &
RUN=$!
trap 'kill $PF $RUN 2>/dev/null' EXIT
watch() { # watch SECONDS
  END=$(( $(date +%s) + $1 ))
  while [ "$(date +%s)" -lt "$END" ] && kill -0 $RUN 2>/dev/null; do
    # The port-forward is the weak link over five hours: put it back if it died.
    kill -0 $PF 2>/dev/null || { kubectl -n lab port-forward deploy/prometheus 19093:9090 >/dev/null 2>&1 & PF=$!; }
    printf '%s\t%s\n' "$(date +%s)" "$(kubectl -n lab get deploy burst -o jsonpath='{.spec.replicas}/{.status.readyReplicas}')" >> "$OUT/replicas.tsv"
    sleep 15
  done
}
START=$(date +%s); watch 3300
kubectl -n lab logs deploy/burst-load --since=60m > "$OUT/requests.log"
MOVED=$(date +%s); kubectl -n lab scale deploy burst-load --replicas=0 >/dev/null
echo "traffic stopped at $(date -u +%H:%M:%S)"
watch "${AFTER:-7800}"
python3 - "$OUT" "$START" "$MOVED" <<'PY'
import json, pathlib, sys, time
out, start, moved = pathlib.Path(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3])
rows = [(int(t), r) for t, r in (l.split("\t") for l in (out / "replicas.tsv").read_text().splitlines())]
hhmmss = lambda t: time.strftime("%H:%M:%S", time.gmtime(t))
first = [r for r in rows if r[0] < moved]
slept = [t for t, r in first if r.startswith("0/")]
reqs = [l.split() for l in (out / "requests.log").read_text().splitlines() if l.strip()]
during = [(t, c) for t, c in reqs]  # the log was cut to the last hour when it was read
failed = [r for r in during if r[1] != "200"]
wakes = []
for line in (out / "journal.jsonl").read_text().splitlines():
    e = json.loads(line)["entry"]
    for ev in e.get("events", []):
        s = ev.get("step", {})
        if ev.get("event") == "verified" and s.get("target") == "burst" and s.get("from") == 0 and s.get("to", 0) > 0:
            wakes.append(e.get("at") or e.get("ts") or 0)
print(f"with traffic: asleep {len(slept) * 15 // 60} of {len(first) * 15 // 60} minutes, {len(during)} requests, {len(failed)} failed")
after = [r for r in rows if r[0] >= moved]
ups = [after[i][0] for i in range(1, len(after)) if after[i - 1][1].startswith("0/") and not after[i][1].startswith("0/")]
print("after the traffic stopped: woken", len(ups), "times at", [hhmmss(t) for t in ups], "; asleep at the end:", after[-1][1])
assert slept, "the model was never put to sleep while it had traffic"
assert during and not failed, f"requests went unanswered or none arrived: {failed}"
assert len(ups) <= 2, "woken for more than two periods after its traffic left"
assert not [t for t in ups if t > after[-1][0] - 2700], "still being woken in the last 45 minutes"
assert after[-1][1].startswith("0/"), "not asleep at the end"
print("moved e2e ok")
PY
