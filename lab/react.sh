#!/bin/sh
# Fast path, live: `run --react` between cycles. Three drills.
#   wake:  both stand-in providers are at zero and nothing is asking for them. Passes only
#          if provider-a stays asleep while the gateway is quiet and is awake and ready
#          once requests for `chat` arrive at the gateway.
#   queue: twenty-four clients on lab/tail-a, which serves eight at a time. Passes only if
#          a second replica is added without waiting for the next cycle.
#   owned: the same flood while an HPA owns lab/tail-a. Passes only if the fast path
#          leaves it alone for a minute, and acts once the HPA is gone.
# Needs `lab/up.sh` and the port-forward on 19090. Takes about seven minutes. The chart needs rbac.autoscalers for the third drill's check in a cluster.
set -eu
cd "$(dirname "$0")"
export KUBECONFIG="$PWD/.kubeconfig"
BIN="${BIN:-../target/release/tokengrid}"
OUT=.cache/react; mkdir -p "$OUT" .cache/no-curves; rm -f "$OUT/journal.jsonl"
replicas() { kubectl -n lab get deploy "$1" -o jsonpath='{.spec.replicas}'; }
ready() { kubectl -n lab get deploy "$1" -o jsonpath='{.status.readyReplicas}'; }
restore() {
  kill "$RUN" 2>/dev/null || true
  kubectl -n lab delete deployment flood --ignore-not-found >/dev/null
  kubectl -n lab delete hpa tail-a --ignore-not-found >/dev/null
  kubectl -n lab scale deploy loadgen provider-a provider-b tail-a --replicas=1 >/dev/null
}
RUN=0; trap restore EXIT
kubectl -n lab scale deploy loadgen provider-a provider-b --replicas=0 >/dev/null
sleep 75   # the gateway's last-minute request count drains to zero
# --max-changes 0: the regular cycle only proposes here, so every change below is the fast path's.
$BIN --curves .cache/no-curves --journal "$OUT/journal.jsonl" run --react 10 --interval 900 --hours 0.1 --max-changes 0 \
  --wake-on 'provider-a=sum(increase(litellm_proxy_total_requests_metric_total{requested_model="chat"}[1m]))' \
  --namespace lab --prom http://127.0.0.1:19090 --settle 15 --approve > "$OUT/run.out" 2> "$OUT/run.err" &
RUN=$!
sleep 45
[ "$(replicas provider-a)" = 0 ] || { echo "woken with no request at the gateway" >&2; exit 1; }
echo "quiet for 45s: provider-a still asleep"

T0=$(date +%s)
kubectl -n lab exec deploy/xc-load -- sh -c 'for i in $(seq 1 90); do curl -s -o /dev/null -m 5 http://gateway.lab.svc:4000/v1/chat/completions \
  -H "Authorization: Bearer $GATEWAY_KEY" -H "content-type: application/json" \
  -d "{\"model\":\"chat\",\"max_tokens\":20,\"messages\":[{\"role\":\"user\",\"content\":\"anyone there\"}]}"; sleep 1; done' &
n=0
until [ "$(ready provider-a)" = 1 ]; do
  n=$((n + 1)); [ "$n" -lt 60 ] || { echo "provider-a was never woken" >&2; tail -5 "$OUT/run.err" >&2; exit 1; }
  sleep 2
done
echo "woken and ready $(( $(date +%s) - T0 ))s after the first request"

kubectl -n lab autoscale deployment tail-a --min=1 --max=3 --cpu-percent=80 >/dev/null 2>&1
kubectl -n lab create deployment flood --image=curlimages/curl:8.11.1 -- /bin/sh -c '
  for i in $(seq 1 24); do (while true; do curl -s -o /dev/null -m 120 http://tail-a.lab.svc:8000/v1/chat/completions \
    -H "content-type: application/json" -d "{\"model\":\"lab/tail-a\",\"max_tokens\":200,\"messages\":[{\"role\":\"user\",\"content\":\"flood\"}]}" || sleep 1; done) & done; wait' >/dev/null
sleep 75   # past the 30 seconds of queueing and several checks
[ "$(replicas tail-a)" = 1 ] && [ "$(wc -l < "$OUT/journal.jsonl")" -eq 1 ] || { echo "the fast path scaled a Deployment an HPA owns" >&2; exit 1; }
echo "flooded for 75s under an HPA: left alone"
kubectl -n lab delete hpa tail-a >/dev/null
T0=$(date +%s)
n=0
until [ "$(ready tail-a)" = 2 ]; do
  n=$((n + 1)); [ "$n" -lt 90 ] || { echo "tail-a never got a second replica" >&2; tail -5 "$OUT/run.err" >&2; exit 1; }
  sleep 2
done
echo "second replica ready $(( $(date +%s) - T0 ))s after the HPA was removed"
# The controller records a change once it has settled and been checked.
n=0
until [ "$(wc -l < "$OUT/journal.jsonl")" -ge 2 ]; do
  n=$((n + 1)); [ "$n" -lt 30 ] || { echo "the second change was never recorded" >&2; exit 1; }
  sleep 2
done
kill "$RUN"; wait "$RUN" 2>/dev/null || true
$BIN journal "$OUT/journal.jsonl"
echo "react e2e ok"
