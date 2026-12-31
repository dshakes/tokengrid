#!/bin/sh
# Traffic follows the weights. A real gateway (Envoy Gateway) serves the HTTPRoute that
# `route --gateway httproute/...` writes, with two real backends behind it. Passes only if
# the share of requests each backend answers moves to each split tokengrid applies.
# lab/httproute.sh proves the writes and the rollback; this proves requests obey them.
# Needs `lab/up.sh`.
set -eu
EG=v1.10.1
N=400   # requests per measurement; at a 60% share one standard deviation is 2.4 points
TOL=8
cd "$(dirname "$0")"
export KUBECONFIG="$PWD/.kubeconfig"
BIN="${BIN:-../target/release/tokengrid}"
OUT=.cache/gateway-traffic; mkdir -p "$OUT"; rm -f "$OUT/journal.jsonl"

helm upgrade -i eg oci://docker.io/envoyproxy/gateway-helm --version "$EG" \
  -n envoy-gateway-system --create-namespace --wait >/dev/null
backend() {
  cat <<YAML
---
apiVersion: apps/v1
kind: Deployment
metadata: { name: $1 }
spec:
  selector: { matchLabels: { app: $1 } }
  template:
    metadata: { labels: { app: $1 } }
    spec:
      containers:
        - name: echo
          image: registry.k8s.io/e2e-test-images/agnhost:2.47
          args: [netexec, --http-port=8000]
---
apiVersion: v1
kind: Service
metadata: { name: $1 }
spec: { selector: { app: $1 }, ports: [{ port: 8000 }] }
YAML
}
clean() {
  kill "$PF1" "$PF2" 2>/dev/null || true
  kubectl -n lab delete httproute/tokengrid-split gateway/tokengrid-split deploy/gpus deploy/provider \
    svc/gpus svc/provider --ignore-not-found >/dev/null
}
PF1=; PF2=; trap clean EXIT
{ backend gpus; backend provider; cat <<YAML; } | kubectl -n lab apply -f - >/dev/null
---
apiVersion: gateway.networking.k8s.io/v1
kind: GatewayClass
metadata: { name: eg }
spec: { controllerName: gateway.envoyproxy.io/gatewayclass-controller }
---
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata: { name: tokengrid-split }
spec:
  gatewayClassName: eg
  listeners: [{ name: http, protocol: HTTP, port: 80 }]
---
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata: { name: tokengrid-split }
spec:
  parentRefs: [{ name: tokengrid-split }]
  rules:
    - backendRefs:
        - { name: gpus, port: 8000, weight: 100 }
        - { name: provider, port: 8000, weight: 0 }
YAML
kubectl -n lab rollout status deploy/gpus deploy/provider --timeout=3m >/dev/null
SEL=gateway.envoyproxy.io/owning-gateway-name=tokengrid-split
n=0; until kubectl -n envoy-gateway-system get deploy -l "$SEL" -o name | grep -q .; do
  n=$((n + 1)); [ "$n" -lt 60 ] || { echo "Envoy Gateway never started a proxy" >&2; exit 1; }; sleep 2
done
kubectl -n envoy-gateway-system wait deploy -l "$SEL" --for=condition=available --timeout=3m >/dev/null
SVC=$(kubectl -n envoy-gateway-system get svc -l "$SEL" -o name)
kubectl -n envoy-gateway-system port-forward "$SVC" 18080:80 >/dev/null 2>&1 & PF1=$!
kubectl -n lab port-forward deploy/prometheus 19091:9090 >/dev/null 2>&1 & PF2=$!
n=0; until curl -sf http://127.0.0.1:18080/hostname >/dev/null && curl -sf http://127.0.0.1:19091/-/ready >/dev/null; do
  n=$((n + 1)); [ "$n" -lt 60 ] || { echo "the gateway never answered" >&2; exit 1; }; sleep 2
done

cat > "$OUT/routes.json" <<JSON
[{"name": "gpus", "price_per_mtok": 0, "tokens_per_min_limit": 6000},
 {"name": "provider", "price_per_mtok": 2, "tokens_per_min_limit": 100000}]
JSON
# Percentage of N requests through the gateway that the `gpus` backend answered.
share() {
  hits=0; i=0
  while [ "$i" -lt "$N" ]; do
    case "$(curl -s http://127.0.0.1:18080/hostname)" in gpus-*) hits=$((hits + 1)) ;; esac
    i=$((i + 1))
  done
  echo $((hits * 100 / N))
}
expect() { # <demand tokens/min> <share of requests the GPUs should answer>
  $BIN --headroom 0 --journal "$OUT/journal.jsonl" route "$OUT/routes.json" --demand-tpm "$1" \
    --gateway httproute/tokengrid-split/0 --namespace lab --prom http://127.0.0.1:19091 \
    --min-share 0 --settle 1 --approve > "$OUT/split-$1.out"
  sleep 5 # the gateway programs its proxy a moment after the object changes
  got=$(share)
  echo "demand $1: weights $(kubectl -n lab get httproute tokengrid-split -o jsonpath='{.spec.rules[0].backendRefs[*].weight}'), gpus answered $got% of $N requests (wanted $2%)"
  [ "$got" -ge $(($2 - TOL)) ] && [ "$got" -le $(($2 + TOL)) ] ||
    { echo "traffic did not follow the weights" >&2; exit 1; }
}
got=$(share); echo "before: gpus answered $got% of $N requests (wanted 100%)"
[ "$got" = 100 ] || { echo "traffic did not start on the GPUs" >&2; exit 1; }
expect 10000 60
expect 7500 80
expect 30000 20
$BIN journal "$OUT/journal.jsonl"
echo "gateway traffic e2e ok"
