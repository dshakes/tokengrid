#!/bin/sh
# Replay the public Azure LLM trace through the lab's llm-d router. Needs uv.
set -eu
cd "$(dirname "$0")"
export KUBECONFIG="$PWD/.kubeconfig"
mkdir -p .cache
[ -s .cache/azure-conv.csv ] || curl -fsSL -o .cache/azure-conv.csv \
  https://raw.githubusercontent.com/Azure/AzurePublicDataset/master/data/AzureLLMInferenceTrace_conv.csv
kubectl -n lab port-forward svc/hot-epp 18081:8081 >/dev/null 2>&1 &
PF=$!; trap 'kill $PF 2>/dev/null' EXIT
sleep 3
uvx --from inference-perf==0.7.1 inference-perf --config_file replay.yml
