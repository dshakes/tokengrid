#!/bin/sh
# Gateway API adapter, live: split traffic on an HTTPRoute's two backendRefs. Passes only if
# the approved split changes the object, and a second split whose verification cannot be
# made is rolled back to the first. Installs only the Gateway API CRDs: no gateway and no
# backend Services, so this proves the writes, not that traffic follows them.
# Needs `lab/up.sh` and the port-forward on 19090.
set -eu
GATEWAY_API=v1.4.1
cd "$(dirname "$0")"
export KUBECONFIG="$PWD/.kubeconfig"
BIN="${BIN:-../target/release/tokengrid}"
OUT=.cache/httproute; mkdir -p "$OUT"; rm -f "$OUT/journal.jsonl"
kubectl apply --server-side -f "https://github.com/kubernetes-sigs/gateway-api/releases/download/$GATEWAY_API/standard-install.yaml" >/dev/null
kubectl wait --for=condition=established crd/httproutes.gateway.networking.k8s.io --timeout=1m >/dev/null
trap 'kubectl -n lab delete httproute tokengrid-split --ignore-not-found >/dev/null' EXIT
kubectl -n lab delete httproute tokengrid-split --ignore-not-found >/dev/null
kubectl -n lab apply -f - >/dev/null <<YAML
apiVersion: gateway.networking.k8s.io/v1
kind: HTTPRoute
metadata:
  name: tokengrid-split
spec:
  rules:
    - backendRefs:
        - { name: gpus, port: 8000, weight: 100 }
        - { name: provider, port: 8000, weight: 0 }
YAML
cat > "$OUT/routes.json" <<JSON
[{"name": "gpus", "price_per_mtok": 0, "tokens_per_min_limit": 6000},
 {"name": "provider", "price_per_mtok": 2, "tokens_per_min_limit": 100000}]
JSON
weights() { kubectl -n lab get httproute tokengrid-split -o jsonpath='{.spec.rules[0].backendRefs[*].weight}'; }
# --headroom 0 keeps the arithmetic plain; --min-share 0 passes whatever the lab's latency is.
split() {
  $BIN --headroom 0 --journal "$OUT/journal.jsonl" route "$OUT/routes.json" --demand-tpm "$1" \
    --gateway httproute/tokengrid-split/0 --namespace lab --prom "$2" --min-share 0 --settle 1 --approve
}

split 10000 http://127.0.0.1:19090 > "$OUT/apply.out"
[ "$(weights)" = "60 40" ] || { echo "weights are $(weights), wanted 60 40" >&2; exit 1; }
echo "applied: 100 0 -> 60 40"

# All of 6000 fits on the GPUs (100 0), but nothing answers on port 1: the check fails.
if split 6000 http://127.0.0.1:1 > "$OUT/rollback.out"; then
  echo "a change that could not be verified was kept" >&2; exit 1
fi
grep -q rolled_back "$OUT/rollback.out" || { echo "no rollback recorded" >&2; cat "$OUT/rollback.out" >&2; exit 1; }
[ "$(weights)" = "60 40" ] || { echo "weights are $(weights) after the rollback, wanted 60 40" >&2; exit 1; }
echo "unverifiable change rolled back: still 60 40"
$BIN journal "$OUT/journal.jsonl"
echo "httproute e2e ok"
