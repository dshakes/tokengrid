#!/bin/sh
# The fleet agent as an in-cluster hub (ADR 0004): installed in the east lab from the chart,
# holding one kubeconfig per cluster. Each kubeconfig carries a service-account token bound
# to the chart's namespaced Role, not an admin credential.
# Passes when the pod's first run finished, saw both clusters, rolled nothing back and
# left an intact journal. Calls the Claude API.
# Needs `lab/xc.sh up` and `lab/xc.sh run` done, ANTHROPIC_API_KEY set, and the image in the
# east cluster: docker build -t $IMAGE .. && kind load docker-image $IMAGE --name decision-lab
# `lab/hub.sh down` removes it from both clusters.
# To run the published release with a goal that needs a write (cover for losing a cluster):
#   IMAGE=ghcr.io/dshakes/tokengrid:v0.0.1 CHART=oci://ghcr.io/dshakes/charts/tokengrid \
#   CHART_VERSION=0.0.1 COVER=1 lab/hub.sh
set -eu
cd "$(dirname "$0")"
IMAGE="${IMAGE:-ghcr.io/dshakes/tokengrid:dev}"
OUT=.cache/hub; mkdir -p "$OUT"
E="kubectl --kubeconfig $PWD/.kubeconfig -n lab"; W="kubectl --kubeconfig $PWD/.kubeconfig-west -n lab"
CHART="${CHART:-../deploy/chart}"
chart() { helm template tokengrid "$CHART" ${CHART_VERSION:+--version "$CHART_VERSION"} -n lab --set image.repository="${IMAGE%:*}" --set image.tag="${IMAGE##*:}" "$@"; }
rbac() { python3 -c 'import sys; print("\n---\n".join(d for d in sys.stdin.read().split("\n---\n") if "\nkind: Deployment" not in d))'; }
if [ "${1:-}" = down ]; then
  chart | $E delete --ignore-not-found -f - >/dev/null
  chart | rbac | $W delete --ignore-not-found -f - >/dev/null
  $E delete --ignore-not-found secret/tokengrid-clusters secret/tokengrid-claude configmap/tokengrid-curves configmap/tokengrid-prices >/dev/null
  $W delete --ignore-not-found service/prometheus-np >/dev/null
  echo "hub removed"; exit 0
fi

# West's Prometheus, reachable from the east cluster over the shared kind network.
$W apply -f - >/dev/null <<'EOF'
apiVersion: v1
kind: Service
metadata: { name: prometheus-np }
spec: { type: NodePort, selector: { app: prometheus }, ports: [{ port: 9090, nodePort: 30090 }] }
EOF
for c in east west; do
  if [ "$c" = east ]; then K="$E"; NAME=decision-lab; else K="$W"; NAME=decision-lab-west; fi
  chart | rbac | $K apply -f - >/dev/null
  kind get kubeconfig --internal --name "$NAME" > "$OUT/$c"
  kubectl --kubeconfig "$OUT/$c" config set-credentials hub --token="$($K create token tokengrid --duration 4h)" >/dev/null
  kubectl --kubeconfig "$OUT/$c" config set-context --current --user=hub --namespace=lab >/dev/null
  kubectl --kubeconfig "$OUT/$c" config unset "users.kind-$NAME" >/dev/null
done
put() { $E create "$@" --dry-run=client -o yaml | $E apply -f - >/dev/null; }
put secret generic tokengrid-clusters --from-file=east="$OUT/east" --from-file=west="$OUT/west"
printf %s "$ANTHROPIC_API_KEY" | put secret generic tokengrid-claude --from-file=ANTHROPIC_API_KEY=/dev/stdin
put configmap tokengrid-curves --from-file=.cache/xc/curves
put configmap tokengrid-prices --from-file=prices.json=.cache/xc/prices.json

$E delete deploy/tokengrid --ignore-not-found >/dev/null   # a fresh pod, so a fresh journal
$E wait --for=delete pod -l app=tokengrid --timeout=90s >/dev/null
GOAL="Serve lab/xc where a token is cheapest. Touch only lab/xc and its gateway weights."
ARGS="--hours=2,--settle=20"
if [ -n "${COVER:-}" ]; then
  GOAL="Keep lab/xc servable if either cluster is lost, at the lowest cost. Apply the plan. Touch only lab/xc and its gateway weights."
  ARGS="--hours=2,--settle=20,--survive-loss"
fi
chart --set-string goal="$GOAL" \
  --set approve=true --set interval=3600 --set curves.configMap=tokengrid-curves \
  --set fleet.kubeconfigSecret=tokengrid-clusters --set fleet.pricesConfigMap=tokengrid-prices \
  --set 'fleet.clusters[0].name=east' --set 'fleet.clusters[0].prometheus=http://prometheus:9090' \
  --set 'fleet.clusters[1].name=west' --set 'fleet.clusters[1].prometheus=http://decision-lab-west-worker:30090' \
  --set fleet.gateway=east:xgw=lab/xc --set "args={$ARGS}" | $E apply -f - >/dev/null
$E rollout status deploy/tokengrid --timeout=120s >/dev/null

i=0; until $E logs deploy/tokengrid 2>/dev/null | grep -q '^}$'; do
  i=$((i + 1)); [ "$i" -lt 60 ] || { $E logs deploy/tokengrid --tail=20 >&2; echo "no finished run after 10 minutes" >&2; exit 1; }
  sleep 10
done
$E logs deploy/tokengrid | python3 -c '
import json, sys
lines = sys.stdin.read().split("\n")
out = json.loads("\n".join(lines[lines.index("{"):lines.index("}") + 1]))
op = out["operate"]
for c in op["changes"]:
    print(c["step"]["target"], c["step"]["from"], "->", c["step"]["to"], c["outcome"])
seen = json.dumps(op["transcript"])
assert "east:" in seen and "west:" in seen, "the run did not see both clusters"
assert op["finish"], "the agent did not finish"
assert not out["dry_run"], "expected a live run"
assert all(c["outcome"] != "rolled_back" for c in op["changes"]), "a change was rolled back"
import os
assert not os.environ.get("COVER") or any(c["outcome"] == "verified" for c in op["changes"]), "expected a verified write"
print(len(op["changes"]), "changes,", op["turns"], "turns,", op["tokens_used"], "tokens")'
$E exec deploy/tokengrid -- /tokengrid journal /var/lib/tokengrid/journal.jsonl | tee "$OUT/journal.txt"
grep -q "^1 entries, chain intact" "$OUT/journal.txt"
# The hub's credentials stop at the chart's Role.
SA=system:serviceaccount:lab:tokengrid
for K in "$E" "$W"; do
  [ "$($K auth can-i patch deployments --as=$SA)" = yes ]
  [ "$($K auth can-i get secrets --as=$SA)" = no ]
  [ "$($K auth can-i patch deployments --as=$SA -n kube-system)" = no ]
done
echo "hub e2e ok"
