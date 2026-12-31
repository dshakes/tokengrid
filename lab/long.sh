#!/bin/sh
# The operator agent left alone in the east lab: installed from the chart with approval,
# one cycle every 15 minutes, while the demand for lab/xc is tripled and restored every
# 100 minutes from outside. Calls the Claude API every cycle.
#   lab/long.sh up       install it and start the demand changes (IMAGE must be in the cluster)
#   lab/long.sh report   cycles, changes, rollbacks and tokens so far
#   lab/long.sh down     remove it
# Needs `lab/up.sh`, `lab/xc.sh up` and `lab/xc.sh run` (for lab/xc's curve), ANTHROPIC_API_KEY.
set -eu
cd "$(dirname "$0")"
IMAGE="${IMAGE:-ghcr.io/dshakes/tokengrid:dev}"
K="kubectl --kubeconfig $PWD/.kubeconfig -n lab"
OUT=.cache/long; mkdir -p "$OUT"
chart() { helm template tokengrid ../deploy/chart -n lab --set image.repository="${IMAGE%:*}" --set image.tag="${IMAGE##*:}" "$@"; }
case "${1:-}" in
up)
  put() { $K create "$@" --dry-run=client -o yaml | $K apply -f - >/dev/null; }
  printf %s "$ANTHROPIC_API_KEY" | put secret generic tokengrid-claude --from-file=ANTHROPIC_API_KEY=/dev/stdin
  put configmap tokengrid-curves --from-file=.cache/xc/curves/east.json
  chart --set-string goal="Keep every model inside its latency target with as few GPUs as that needs. Size lab/xc to its demand. Leave the gateway weights alone." \
    --set approve=true --set interval=900 --set curves.configMap=tokengrid-curves | $K apply -f - >/dev/null
  $K rollout status deploy/tokengrid --timeout=120s >/dev/null
  date +%s > "$OUT/start"
  # Demand for lab/xc: tripled, then restored, every 100 minutes.
  nohup sh -c "n=3; while sleep 6000; do $K scale deploy xc-load --replicas=\$n >/dev/null; echo \"\$(date -u +%H:%M) xc-load=\$n\"; n=\$((4 - n)); done" > "$OUT/demand.log" 2>&1 &
  echo $! > "$OUT/demand.pid"
  echo "running; lab/long.sh report shows progress" ;;
report)
  $K logs deploy/tokengrid --tail=-1 > "$OUT/log.txt"
  python3 - "$OUT" <<'PY'
import json, pathlib, sys, time
out = pathlib.Path(sys.argv[1])
dec, text, runs, i = json.JSONDecoder(), (out / "log.txt").read_text(), [], 0
while (i := text.find('{\n  "', i)) >= 0:
    try:
        obj, end = dec.raw_decode(text, i)
    except ValueError:
        i += 1; continue
    i = end
    if "operate" in obj: runs.append(obj["operate"])
changes = [c for r in runs for c in r["changes"]]
by = {}
for c in changes: by[c["outcome"]] = by.get(c["outcome"], 0) + 1
hours = (time.time() - int((out / "start").read_text())) / 3600
print(f"{hours:.1f} hours, {len(runs)} cycles, {sum(1 for r in runs if r.get('finish'))} finished, "
      f"{len(changes)} changes {by}, {sum(r['tokens_used'] for r in runs)} tokens")
for c in changes: print(" ", c["step"]["target"], c["step"]["from"], "->", c["step"]["to"], c["outcome"])
PY
  $K get deploy tokengrid -o jsonpath='restarts: {.status.observedGeneration}{"\n"}' >/dev/null
  $K get pod -l app=tokengrid -o jsonpath='{range .items[*]}pod restarts: {.status.containerStatuses[0].restartCount}{"\n"}{end}'
  cat "$OUT/demand.log" 2>/dev/null || true ;;
down)
  kill "$(cat "$OUT/demand.pid" 2>/dev/null)" 2>/dev/null || true
  chart | $K delete --ignore-not-found -f - >/dev/null
  $K delete --ignore-not-found secret/tokengrid-claude configmap/tokengrid-curves >/dev/null
  $K scale deploy xc-load --replicas=1 >/dev/null
  echo "removed" ;;
*) echo "usage: long.sh up|report|down" >&2; exit 1 ;;
esac
