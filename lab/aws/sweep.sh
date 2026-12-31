#!/bin/sh
# Stepped load test from inside the AWS lab. Output feeds `tokengrid curve`.
#   lab/aws/sweep.sh chat-a10g "4 8 16 24 32 48 64 96"
#   MODEL=lab/big TOKENIZER=Qwen/Qwen2.5-7B-Instruct lab/aws/sweep.sh big "1 2 4 6 8 12 16"
set -eu
SVC="${1:?usage: sweep.sh <service> \"<rates>\"}"; RATES="${2:-2 4 8 12 16 24 32 48}"
cd "$(dirname "$0")/.."
export KUBECONFIG="$PWD/.kubeconfig-aws"
START=$(date +%s)
OUT=".cache/sweep/aws-$SVC-$START"; mkdir -p "$OUT"
cat > "$OUT/config.yml" <<CFG
load:
  type: poisson
  base_seed: 12345
  stages:
$(for r in $RATES; do echo "    - { rate: $r, duration: ${STAGE_SECS:-40} }"; done)
api: { type: completion, streaming: true }
server: { type: vllm, model_name: ${MODEL:-lab/chat}, base_url: "http://$SVC.lab.svc:8000", ignore_eos: true }
tokenizer: { pretrained_model_name_or_path: ${TOKENIZER:-Qwen/Qwen2.5-1.5B-Instruct} }
data:
  type: random
  input_distribution: { min: 100, max: 300, mean: 200, std_dev: 40, total_count: 500 }
  output_distribution: { min: 100, max: 100, mean: 100, std_dev: 0, total_count: 500 }
report:
  request_lifecycle: { summary: true, per_stage: true, per_request: false }
storage:
  local_storage: { path: /tmp/out-$START }
CFG
kubectl -n lab cp "$OUT/config.yml" perf:/tmp/config-$START.yml
kubectl -n lab exec perf -- inference-perf --config_file /tmp/config-$START.yml
echo "$START:$(date +%s)" > "$OUT/window"
kubectl -n lab cp "perf:/tmp/out-$START" "$OUT" >/dev/null
echo "$OUT"
