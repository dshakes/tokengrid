#!/bin/sh
# Stage 1 measurement: step the request rate against ONE model server and record
# latency at each step. Output feeds `tokengrid curve`. Needs uv.
#   lab/sweep.sh mid       # the L40S-backed simulator
#   lab/sweep.sh tail-b    # an A100-backed simulator
#   LAB_KUBECONFIG=$PWD/lab/.kubeconfig-west lab/sweep.sh xc west   # another lab cluster, results in .cache/sweep/west
set -eu
SVC="${1:?usage: sweep.sh <service> [output name]}"
cd "$(dirname "$0")"
export KUBECONFIG="${LAB_KUBECONFIG:-$PWD/.kubeconfig}"
OUT=".cache/sweep/${2:-$SVC}"; mkdir -p "$OUT"
cat > "$OUT/config.yml" <<CFG
load:
  type: poisson
  base_seed: 12345
  stages:
$(for r in 1 2 3 4 5 6 7 8; do echo "    - { rate: $r, duration: 45 }"; done)
api: { type: completion, streaming: true }
server: { type: vllm, model_name: lab/$SVC, base_url: "http://127.0.0.1:18082", ignore_eos: true }
tokenizer: { pretrained_model_name_or_path: Qwen/Qwen2.5-0.5B-Instruct }
data:
  type: random
  input_distribution: { min: 100, max: 300, mean: 200, std_dev: 40, total_count: 500 }
  output_distribution: { min: 100, max: 100, mean: 100, std_dev: 0, total_count: 500 }
report:
  request_lifecycle: { summary: true, per_stage: true, per_request: false }
storage:
  local_storage: { path: $OUT }
CFG
kubectl -n lab port-forward "svc/$SVC" 18082:8000 >/dev/null 2>&1 &
PF=$!; trap 'kill $PF 2>/dev/null' EXIT
sleep 3
START=$(date +%s)
uvx --from inference-perf==0.7.1 inference-perf --config_file "$OUT/config.yml"
# Keep this test out of demand: pass it as --exclude-window "$(cat .cache/sweep/<svc>/window)".
echo "$START:$(date +%s)" > "$OUT/window"
