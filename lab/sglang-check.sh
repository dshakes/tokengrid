#!/bin/bash
# One real SGLang server on one GPU, read by tokengrid through Prometheus.
# Results go to the serial console between TG-BEGIN and TG-END. The instance terminates itself.
shutdown -h +55
L=/var/log/tg.log
out() { echo "TG| $*" | tee -a $L > /dev/console; }
fail() { out "FAILED: $*"; tail -c 3000 $L | sed 's/^/TG-LOG| /' > /dev/console; out "TG-END"; shutdown -h now; exit 1; }
exec >> $L 2>&1
set -x
out "TG-BEGIN $(date -u)"
nvidia-smi --query-gpu=name,memory.total --format=csv,noheader | while read -r l; do out "gpu: $l"; done

docker run -d --gpus all --name sgl --shm-size 8g --network host lmsysorg/sglang:latest \
  python3 -m sglang.launch_server --model-path Qwen/Qwen2.5-0.5B-Instruct \
  --host 0.0.0.0 --port 30000 --enable-metrics || fail "sglang container did not start"
docker run -d --gpus all --cap-add SYS_ADMIN --name dcgm --network host \
  nvcr.io/nvidia/k8s/dcgm-exporter:4.2.3-4.1.3-ubuntu22.04 || out "dcgm exporter did not start"

mkdir -p /opt/prom && cat > /opt/prom/prometheus.yml <<'EOF'
global: { scrape_interval: 5s }
scrape_configs:
  - job_name: sglang
    static_configs: [{ targets: ['localhost:30000'], labels: { pod: sglang-0 } }]
  - job_name: dcgm
    static_configs: [{ targets: ['localhost:9400'], labels: { pod: sglang-0, Hostname: gpu-host } }]
EOF
docker run -d --name prom --network host -v /opt/prom:/etc/prometheus prom/prometheus:v3.1.0 || fail "prometheus did not start"

for i in $(seq 1 120); do curl -sf localhost:30000/health >/dev/null && break; sleep 10; done
curl -sf localhost:30000/health >/dev/null || { docker logs --tail 40 sgl; fail "sglang never became healthy"; }
out "sglang: $(docker exec sgl python3 -c 'import sglang;print(sglang.__version__)')"

ask() { curl -s localhost:30000/v1/chat/completions -H 'content-type: application/json' \
  -d "{\"model\":\"Qwen/Qwen2.5-0.5B-Instruct\",\"stream\":$1,\"max_tokens\":64,\"messages\":[{\"role\":\"user\",\"content\":\"Name three rivers. $2\"}]}" >/dev/null; }
# Six minutes of traffic, so every five-minute query has a full window.
for i in $(seq 1 72); do ask true $i & ask false $i & sleep 5; done; wait
sleep 15

out "--- names on the server's own /metrics"
for m in num_running_reqs num_queue_reqs generation_tokens_total time_to_first_token_seconds_count; do
  out "sglang:$m $(curl -s localhost:30000/metrics | grep -c "^sglang:$m")"; done
out "ttft bucket le=1.0: $(curl -s localhost:30000/metrics | grep 'sglang:time_to_first_token_seconds_bucket' | grep -c 'le="1.0"')"
out "model label: $(curl -s localhost:30000/metrics | grep '^sglang:generation_tokens_total' | head -1)"
out "dcgm series: $(curl -s localhost:9400/metrics | grep -c '^DCGM_FI_DEV_GPU_UTIL')"

cd /opt && V=v0.0.4 && T=tokengrid-x86_64-unknown-linux-gnu.tar.gz
curl -sfLO https://github.com/dshakes/tokengrid/releases/download/$V/$T
curl -sfLO https://github.com/dshakes/tokengrid/releases/download/$V/sha256sums.txt
sha256sum -c sha256sums.txt --ignore-missing || fail "checksum"
tar xzf $T && out "$(./tokengrid --version)"

out "--- tokengrid --model-server sglang prom"
./tokengrid --model-server sglang prom --url http://localhost:9090 --hours 0.1 2>&1 | while IFS= read -r l; do out "$l"; done
out "exit ${PIPESTATUS[0]}"
out "--- same, json"
./tokengrid --model-server sglang --json prom --url http://localhost:9090 --hours 0.1 2>&1 | head -c 2500 | while IFS= read -r l; do out "$l"; done
out "--- without the preset (vLLM names), for contrast"
./tokengrid prom --url http://localhost:9090 --hours 0.1 2>&1 | head -8 | while IFS= read -r l; do out "$l"; done
out "--- mcp latency tool"
( printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"check","version":"0"}}}' \
  '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"latency","arguments":{"minutes":5}}}'; sleep 8 ) |
  ./tokengrid --model-server sglang mcp --url http://localhost:9090 2>&1 | tail -1 | head -c 600 | while IFS= read -r l; do out "$l"; done
out "TG-END $(date -u)"
shutdown -h now
