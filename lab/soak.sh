#!/bin/sh
# Sleep-and-wake soak: the controller, with approval, on a model used for one minute
# in every 40 (lab/xc/burst.yaml in the west cluster). Passes only if the model was put
# to sleep, was awake again before its next burst, and every request got an answer.
# Needs `lab/xc.sh up`, and the burst model awake through at least one burst in the last hour
# (the forecast learns only from traffic that was served). Takes 55 minutes.
set -eu
cd "$(dirname "$0")"
export KUBECONFIG="$PWD/.kubeconfig-west"
BIN="${BIN:-../target/release/tokengrid}"
OUT=.cache/soak; mkdir -p "$OUT" .cache/no-curves; rm -f "$OUT/journal.jsonl"; : > "$OUT/replicas.tsv"
kubectl -n lab port-forward deploy/prometheus 19093:9090 >/dev/null 2>&1 &
PF=$!
$BIN --curves .cache/no-curves --forecast-mins 5 --season-mins 40 --journal "$OUT/journal.jsonl" \
  run --hours 1 --interval 60 --settle 30 --namespace lab --prom http://127.0.0.1:19093 --approve \
  > "$OUT/run.out" 2> "$OUT/run.err" &
RUN=$!
trap 'kill $PF $RUN 2>/dev/null' EXIT
END=$(( $(date +%s) + ${SOAK_SECS:-3300} ))
while [ "$(date +%s)" -lt "$END" ] && kill -0 $RUN 2>/dev/null; do
  printf '%s\t%s\n' "$(date -u +%H:%M:%S)" "$(kubectl -n lab get deploy burst -o jsonpath='{.spec.replicas}/{.status.readyReplicas}')" >> "$OUT/replicas.tsv"
  sleep 15
done
kubectl -n lab logs deploy/burst-load > "$OUT/requests.log"
python3 - "$OUT" <<'PY'
import sys, pathlib
out = pathlib.Path(sys.argv[1])
rows = [l.split("\t") for l in (out / "replicas.tsv").read_text().splitlines()]
start, slept = rows[0][0], [t for t, r in rows if r.startswith("0/")]
reqs = [l.split() for l in (out / "requests.log").read_text().splitlines() if l.strip()]
during = [(t, code) for t, code in reqs if t >= start]
failed = [r for r in during if r[1] != "200"]
after_sleep = [r for r in during if slept and r[0] > slept[0]]
print(f"asleep for {len(slept) * 15 // 60} of {len(rows) * 15 // 60} minutes; {len(during)} requests during the soak, {len(failed)} failed; {len(after_sleep)} arrived after the first sleep")
assert slept, "the model was never put to sleep"
assert after_sleep, "no burst arrived after the model slept: run longer"
assert not failed, f"requests went unanswered: {failed}"
print("soak ok")
PY
