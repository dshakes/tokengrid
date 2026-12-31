#!/bin/bash
# The controller left alone for three days. EC2 user data for one small instance: a kind
# cluster with simulated GPUs, the burst model of lab/soak.sh (five requests every 40
# minutes), and `tokengrid run --approve` sleeping and waking it on a forecast for 72 hours.
# No model is called and no secret is on the instance.
#
#   aws ec2 run-instances --image-id <ubuntu 22.04 amd64> --instance-type m5.large \
#     --instance-initiated-shutdown-behavior stop --user-data file://lab/aws/soak-days.sh \
#     --block-device-mappings 'DeviceName=/dev/sda1,Ebs={VolumeSize=40,VolumeType=gp3}'
#   aws ec2 get-console-output --instance-id <id> --latest --output text | grep 'TG|'
#
# One line an hour goes to the serial console. At the end the instance stops (it is not
# terminated): the result stays in /var/log/tg-result.txt and is printed again on every
# boot. Terminate it once the result is read. About $7.
HOURS=${HOURS:-72}
shutdown -h +$(( (HOURS + 4) * 60 ))
L=/var/log/tg.log; R=/var/log/tg-result.txt
out() { echo "TG| $*" | tee -a $R > /dev/console; }
fail() { out "FAILED: $*"; tail -c 3000 $L | sed 's/^/TG-LOG| /' > /dev/console; out "TG-END"; sleep 600; shutdown -h now; exit 1; }
exec >> $L 2>&1
set -x
export HOME=/root DEBIAN_FRONTEND=noninteractive
cat > /etc/systemd/system/tg-result.service <<'EOF'
[Unit]
Description=Print the soak result to the serial console
After=multi-user.target
[Service]
Type=oneshot
ExecStart=/bin/sh -c 'cat /var/log/tg-result.txt > /dev/console'
[Install]
WantedBy=multi-user.target
EOF
systemctl enable tg-result.service
out "TG-BEGIN $(date -u) hours=$HOURS"

apt-get update -q && apt-get install -yq docker.io git curl || fail "packages"
cd /usr/local/bin
curl -sfLo kind https://kind.sigs.k8s.io/dl/v0.33.0/kind-linux-amd64 || fail "kind"
curl -sfLo kubectl https://dl.k8s.io/release/v1.38.0/bin/linux/amd64/kubectl || fail "kubectl"
curl -sfL https://get.helm.sh/helm-v4.3.3-linux-amd64.tar.gz | tar xz --strip-components=1 linux-amd64/helm || fail "helm"
V=v0.0.5; A=tokengrid-x86_64-unknown-linux-gnu.tar.gz
cd /opt && curl -sfLO https://github.com/dshakes/tokengrid/releases/download/$V/$A &&
  curl -sfLO https://github.com/dshakes/tokengrid/releases/download/$V/sha256sums.txt &&
  sha256sum -c sha256sums.txt --ignore-missing && tar xzf $A -C /usr/local/bin || fail "tokengrid"
chmod +x /usr/local/bin/kind /usr/local/bin/kubectl /usr/local/bin/helm
out "$(tokengrid --version)"
git clone -q --branch $V https://github.com/dshakes/tokengrid /opt/tokengrid || fail "clone"
cd /opt/tokengrid/lab
export KUBECONFIG=/opt/west.kubeconfig
kind create cluster --name decision-lab-west --config xc/kind-west.yaml || fail "kind cluster"
helm upgrade -i gpu-operator oci://ghcr.io/run-ai/fake-gpu-operator/fake-gpu-operator \
  --namespace gpu-operator --create-namespace --version 0.2.1 -f xc/gpu-west.yaml || fail "gpu operator"
n=0; until kubectl apply -f prometheus.yaml -f xc/burst.yaml; do
  n=$((n + 1)); [ "$n" -lt 30 ] || fail "manifests"; sleep 10
done
kubectl -n lab rollout status deploy/prometheus deploy/burst --timeout=10m || fail "the burst model never started"
out "cluster up; learning two bursts before the controller starts"
sleep 5400 # the forecast learns only from traffic that was served

O=/opt/soak; mkdir -p $O/no-curves
(while true; do kubectl -n lab port-forward deploy/prometheus 19093:9090; sleep 2; done) >/dev/null 2>&1 &
sleep 5
START=$(date -u +%Y-%m-%dT%H:%M:%SZ); T0=$(date +%s); RESTARTS=0
controller() {
  tokengrid --curves $O/no-curves --forecast-mins 5 --season-mins 40 --journal $O/journal.jsonl \
    run --hours 1 --interval 60 --settle 30 --namespace lab --prom http://127.0.0.1:19093 --approve \
    >> $O/run.out 2>> $O/run.err &
  RUN=$!
}
controller
summary() {
  kubectl -n lab logs deploy/burst-load --since-time="$START" > $O/requests.log 2>/dev/null
  rows=$(wc -l < $O/replicas.tsv); slept=$(awk -F'\t' '$2 ~ /^0\//' $O/replicas.tsv | wc -l)
  reqs=$(grep -c . $O/requests.log); bad=$(grep -c -v ' 200$' $O/requests.log)
  echo "asleep $((slept / 4)) of $((rows / 4)) min; requests $reqs, failed $bad; $(tokengrid journal $O/journal.jsonl 2>&1 | tail -1); controller restarts $RESTARTS; load pod restarts $(kubectl -n lab get pod -l app=burst-load -o jsonpath='{.items[0].status.containerStatuses[0].restartCount}')"
}
: > $O/replicas.tsv; H=0
set +x
while [ $(( $(date +%s) - T0 )) -lt $((HOURS * 3600)) ]; do
  printf '%s\t%s\n' "$(date -u +%FT%T)" "$(kubectl -n lab get deploy burst -o jsonpath='{.spec.replicas}/{.status.readyReplicas}')" >> $O/replicas.tsv
  if ! kill -0 $RUN 2>/dev/null; then
    RESTARTS=$((RESTARTS + 1)); out "controller exited at $(date -u +%FT%T): $(tail -1 $O/run.err | cut -c1-200)"; controller
  fi
  if [ $(( ($(date +%s) - T0) / 3600 )) -gt $H ]; then H=$((H + 1)); out "h=$H $(summary)"; fi
  sleep 15
done
kill $RUN
out "RESULT after $HOURS hours: $(summary)"
out "TG-END $(date -u)"
shutdown -h now
