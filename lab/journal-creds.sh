#!/bin/sh
# The replicated journal on a NATS server in operator mode: clients sign in with a
# credentials file (NATS_CREDS), a JWT and a key issued by the server's operator. Passes only
# if a cycle records and reads back with the issued file, and is refused with no file and
# with a file issued by another operator. One server in Docker; lab/journal-tls.sh covers
# a token with TLS. Needs `lab/up.sh`, `cargo build --release` and docker.
set -eu
cd "$(dirname "$0")"
export KUBECONFIG="$PWD/.kubeconfig"
BIN="${BIN:-../target/release/tokengrid}"
OUT="$PWD/.cache/journal-creds"; rm -rf "$OUT"; mkdir -p "$OUT/ours" "$OUT/theirs" .cache/no-curves
unset NATS_CREDS NATS_TOKEN NATS_CA

# issue <dir> <operator>: an operator, an account allowed JetStream, a user and its file.
issue() {
  docker run --rm -v "$1:/nsc" -e NSC_HOME=/nsc/home -e NKEYS_PATH=/nsc/keys \
    -e XDG_DATA_HOME=/nsc/data -e XDG_CONFIG_HOME=/nsc/config natsio/nats-box:latest sh -c "
      set -e
      nsc add operator -n $2 --sys
      nsc add account -n A
      nsc edit account A --js-disk-storage -1 --js-mem-storage -1 --js-streams -1 --js-consumer -1
      nsc add user -n writer -a A
      nsc generate config --mem-resolver --sys-account SYS > /nsc/resolver.conf
      nsc generate creds -a A -n writer > /nsc/writer.creds
      chmod 644 /nsc/resolver.conf /nsc/writer.creds" >/dev/null 2>&1
}
issue "$OUT/ours" lab
issue "$OUT/theirs" stranger
cat > "$OUT/ours/nats.conf" <<CONF
port: 4222
jetstream { store_dir: /tmp/js }
include resolver.conf
CONF

PF=
trap 'kill $PF 2>/dev/null || true; docker rm -f tokengrid-nats-creds >/dev/null 2>&1 || true' EXIT
docker rm -f tokengrid-nats-creds >/dev/null 2>&1 || true
docker run -d --name tokengrid-nats-creds -p 127.0.0.1:14225:4222 -v "$OUT/ours:/etc/nats:ro" \
  nats:2.12-alpine -c /etc/nats/nats.conf >/dev/null
kubectl -n lab port-forward deploy/prometheus 19093:9090 >/dev/null 2>&1 & PF=$!
n=0; until nc -z 127.0.0.1 14225 2>/dev/null && curl -sf http://127.0.0.1:19093/-/ready >/dev/null; do
  n=$((n + 1)); [ "$n" -lt 30 ] || { echo "NATS or Prometheus never answered" >&2; docker logs tokengrid-nats-creds 2>&1 | tail -5 >&2; exit 1; }; sleep 1
done

J="nats://127.0.0.1:14225/tokengrid-$(date +%s)"
refused() { # refused <what> <command...>: the command must fail
  what=$1; shift
  if "$@" > "$OUT/refused.out" 2>&1; then echo "accepted $what" >&2; exit 1; fi
  echo "refused $what: $(tail -1 "$OUT/refused.out" | cut -c1-110)"
}

NATS_CREDS="$OUT/ours/writer.creds" "$BIN" --curves .cache/no-curves --journal "$J" --journal-replicas 1 \
  run --once --hours 0.1 --namespace lab --prom http://127.0.0.1:19093 > "$OUT/first.json"
grep -q '"dry_run": true' "$OUT/first.json" || { echo "the cycle had nothing to record: is the lab up and quiet on the tail models?" >&2; exit 1; }
NATS_CREDS="$OUT/ours/writer.creds" "$BIN" journal "$J" | tee "$OUT/verify.txt"
grep -q '^1 entries, chain intact' "$OUT/verify.txt"

refused "a client with no credentials file" "$BIN" journal "$J"
refused "a file issued by another operator" env NATS_CREDS="$OUT/theirs/writer.creds" "$BIN" journal "$J"
echo "journal creds e2e ok"
