#!/bin/bash
# AMD's device-metrics-exporter, built from source in its mock mode (no AMD GPU: the GPU
# agent is AMD's own mock), read by tokengrid's AMD preset through Prometheus.
# EC2 user data for Ubuntu 22.04 on a c5.4xlarge with a 120 GB disk; the build takes 12 minutes.
# Results go to the serial console between TG-BEGIN and TG-END (lab/amd-check.txt is one run).
# The instance shuts itself down.
shutdown -h +100
L=/var/log/tg.log
out() { echo "TG| $*" | tee -a $L > /dev/console; }
fail() { out "FAILED: $*"; tail -c 3500 $L | sed 's/^/TG-LOG| /' > /dev/console; out "TG-END"; sleep 420; shutdown -h now; exit 1; }
exec >> $L 2>&1
set -x
export HOME=/root DEBIAN_FRONTEND=noninteractive CI=1
out "TG-BEGIN $(date -u)"
apt-get update -q && apt-get install -yq docker.io make git curl || fail "packages"
V=v1.5.4
git clone -q --branch $V https://github.com/ROCm/device-metrics-exporter /opt/dme || fail "clone"
git config --global url.https://github.com/.insteadOf git@github.com:
cd /opt/dme && git submodule update --init --recursive || out "submodules incomplete"
out "source: $V $(git rev-parse --short HEAD)"
make build-dev-container > /var/log/dme-builder.log 2>&1 || { tail -c 2500 /var/log/dme-builder.log >> $L; fail "builder image"; }
out "builder image built"
B=docker.io/rocm/device-metrics-exporter-build:v1.10 # DOCKER_REGISTRY and DOCKER_BUILDER_TAG in its Makefile
docker image inspect $B >/dev/null || { docker images >> $L; fail "builder image name"; }
W=/usr/src/github.com/ROCm/device-metrics-exporter
docker run --rm --privileged -e GIT_COMMIT=$(git rev-parse --short HEAD) -e GIT_VERSION=$V -e BUILD_DATE=$(date -u +%F) \
  -v /opt/dme:$W -w $W "$B" \
  bash -c "cd $W && source ~/.bashrc; git config --global --add safe.directory $W && make docker-mock" \
  > /var/log/dme-mock.log 2>&1 || { tail -c 3000 /var/log/dme-mock.log >> $L; fail "mock image build"; }
T=$(find /opt/dme -name '*mock*.tar.gz' -size +1M | head -1)
[ -n "$T" ] || { find /opt/dme -name '*.tar.gz' -size +1M | head >> $L; tail -c 2000 /var/log/dme-mock.log >> $L; fail "no mock image archive"; }
IMG=$(docker load -i "$T" | sed -n 's/^Loaded image: //p' | head -1)
out "mock image: $IMG"
(while sleep 30; do out "alive $(date -u +%T) containers: $(docker ps --format "{{.Names}}" | tr "\n" " ")"; done) &
docker run -d --name dme -p 5000:5000 "$IMG" || fail "mock exporter did not start"
for i in $(seq 1 60); do curl -sf localhost:5000/metrics | grep -q '^gpu_' && break; sleep 5; done
curl -sf localhost:5000/metrics > /tmp/m.txt || { docker logs --tail 40 dme; fail "exporter never served metrics on :5000"; }
out "--- the exporter's own /metrics"
out "series: $(grep -c '^gpu_' /tmp/m.txt), GPUs: $(grep -c '^gpu_gfx_activity' /tmp/m.txt)"
grep '^gpu_gfx_activity' /tmp/m.txt | head -2 | cut -c1-600 | while IFS= read -r l; do out "$l"; done

mkdir -p /opt/prom && cat > /opt/prom/prometheus.yml <<'EOF'
global: { scrape_interval: 5s }
scrape_configs:
  - job_name: amd
    static_configs: [{ targets: ['localhost:5000'] }]
EOF
docker run -d --name prom --network host -v /opt/prom:/etc/prometheus prom/prometheus:v3.1.0 || fail "prometheus did not start"
out "prometheus started"
sleep 420 # every query looks back five minutes

cd /opt && R=v0.0.5 && A=tokengrid-x86_64-unknown-linux-gnu.tar.gz
curl -sfLO https://github.com/dshakes/tokengrid/releases/download/$R/$A
curl -sfLO https://github.com/dshakes/tokengrid/releases/download/$R/sha256sums.txt
sha256sum -c sha256sums.txt --ignore-missing || fail "checksum"
tar xzf $A && out "$(./tokengrid --version)"
out "--- tokengrid --gpu-vendor amd prom"
./tokengrid --gpu-vendor amd prom --url http://localhost:9090 --hours 0.1 2>&1 | head -20 | while IFS= read -r l; do out "$l"; done
out "exit ${PIPESTATUS[0]}"
out "--- without the preset (NVIDIA names), for contrast"
./tokengrid prom --url http://localhost:9090 --hours 0.1 2>&1 | head -4 | while IFS= read -r l; do out "$l"; done
out "TG-END $(date -u)"
shutdown -h now
