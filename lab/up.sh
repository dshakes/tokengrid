#!/bin/sh
# Local lab: kind + simulated GPUs + llm-d router + GPU-free vLLM simulator
# + Kueue + LiteLLM gateway + Prometheus. Uses its own kubeconfig; other contexts are not touched.
#   lab/up.sh          create and deploy
#   lab/up.sh down     delete the cluster
# Every version is pinned here. Change one, then run lab/e2e.sh.
set -eu
FAKE_GPU=0.2.1
KUEUE=v0.20.3
GAIE=v1.6.2
ROUTER_CRDS=v1.1.0
ROUTER_CHART=v0 # llm-d publishes only a floating v0 chart tag today

cd "$(dirname "$0")"
export KUBECONFIG="$PWD/.kubeconfig"
if [ "${1:-}" = down ]; then exec kind delete cluster --name decision-lab; fi
kind get clusters | grep -qx decision-lab || kind create cluster --name decision-lab --config kind.yaml

helm upgrade -i gpu-operator oci://ghcr.io/run-ai/fake-gpu-operator/fake-gpu-operator \
  --namespace gpu-operator --create-namespace --version "$FAKE_GPU" -f gpu-values.yaml
kubectl apply --server-side -f "https://github.com/kubernetes-sigs/kueue/releases/download/$KUEUE/manifests.yaml"
kubectl apply -f "https://github.com/kubernetes-sigs/gateway-api-inference-extension/releases/download/$GAIE/v1-manifests.yaml"
kubectl apply -f "https://github.com/llm-d/llm-d-router/releases/download/$ROUTER_CRDS/manifests.yaml"
# Kueue's webhook admits every Deployment: it must be up before anything else deploys.
kubectl -n kueue-system wait deploy/kueue-controller-manager --for=condition=available --timeout=5m

# "Available" comes a moment before the webhook answers, so retry.
n=0
until kubectl apply -f prometheus.yaml -f fleet.yaml -f kueue.yaml -f gateway.yaml -f dynamo.yaml; do
  n=$((n + 1)); [ "$n" -lt 24 ] || { echo "Kueue webhook never answered" >&2; exit 1; }
  sleep 5
done
# The gateway's key is generated here and lives only in the cluster.
kubectl -n lab get secret gateway-key >/dev/null 2>&1 ||
  kubectl -n lab create secret generic gateway-key --from-literal=key="sk-$(openssl rand -hex 32)"
helm upgrade -i hot oci://ghcr.io/llm-d/charts/llm-d-router-standalone --version "$ROUTER_CHART" -n lab -f router-values.yaml
for d in prometheus hot hot-epp provider-a provider-b gateway; do kubectl -n lab rollout status "deploy/$d" --timeout=5m; done
for _ in 1 2 3; do kubectl create -f batch-job.yaml; done

cat <<MSG
Lab is up. Next:
  lab/replay.sh    replay the public Azure trace through the llm-d router
  lab/e2e.sh       check the observer against the lab's known layout
MSG
