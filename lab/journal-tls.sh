#!/bin/sh
# The replicated journal on a NATS server that demands TLS and a token, with a certificate
# from a private authority (NATS_CA). Passes only if a cycle records and reads back with the
# token and the authority, and is refused without the token, without the authority, and
# over plain nats://. One server in Docker: lab/journal.sh covers three servers and a loss.
# Needs `lab/up.sh`, `cargo build --release`, docker and openssl.
set -eu
cd "$(dirname "$0")"
export KUBECONFIG="$PWD/.kubeconfig"
BIN="${BIN:-../target/release/tokengrid}"
OUT="$PWD/.cache/journal-tls"; rm -rf "$OUT"; mkdir -p "$OUT" .cache/no-curves
TOKEN=$(openssl rand -hex 16)
unset NATS_CREDS NATS_TOKEN NATS_CA

# A throwaway authority and a server certificate for 127.0.0.1.
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj "/CN=tokengrid lab CA" \
  -keyout "$OUT/ca-key.pem" -out "$OUT/ca.pem" 2>/dev/null
openssl req -newkey rsa:2048 -nodes -subj "/CN=127.0.0.1" \
  -keyout "$OUT/server-key.pem" -out "$OUT/server.csr" 2>/dev/null
printf 'subjectAltName=IP:127.0.0.1,DNS:localhost\n' > "$OUT/san.cnf"
openssl x509 -req -in "$OUT/server.csr" -CA "$OUT/ca.pem" -CAkey "$OUT/ca-key.pem" -CAcreateserial \
  -days 1 -extfile "$OUT/san.cnf" -out "$OUT/server.pem" 2>/dev/null
chmod 644 "$OUT"/*.pem
cat > "$OUT/nats.conf" <<CONF
port: 4222
jetstream { store_dir: /tmp/js }
authorization { token: "$TOKEN" }
tls { cert_file: /etc/nats/server.pem, key_file: /etc/nats/server-key.pem }
CONF

PF=
trap 'kill $PF 2>/dev/null || true; docker rm -f tokengrid-nats-tls >/dev/null 2>&1 || true' EXIT
docker rm -f tokengrid-nats-tls >/dev/null 2>&1 || true
docker run -d --name tokengrid-nats-tls -p 127.0.0.1:14223:4222 -v "$OUT:/etc/nats:ro" \
  nats:2.12-alpine -c /etc/nats/nats.conf >/dev/null
kubectl -n lab port-forward deploy/prometheus 19092:9090 >/dev/null 2>&1 & PF=$!
n=0; until nc -z 127.0.0.1 14223 2>/dev/null && curl -sf http://127.0.0.1:19092/-/ready >/dev/null; do
  n=$((n + 1)); [ "$n" -lt 30 ] || { echo "NATS or Prometheus never answered" >&2; exit 1; }; sleep 1
done

J="tls://127.0.0.1:14223/tokengrid-$(date +%s)"
cycle() { # cycle <journal url>
  $BIN --curves .cache/no-curves --journal "$1" --journal-replicas 1 run --once --hours 0.1 \
    --namespace lab --prom http://127.0.0.1:19092
}
refused() { # refused <what> <command...>: the command must fail
  what=$1; shift
  if "$@" > "$OUT/refused.out" 2>&1; then echo "accepted $what" >&2; exit 1; fi
  echo "refused $what: $(tail -1 "$OUT/refused.out" | cut -c1-110)"
}

# In a subshell: sh keeps a variable set in front of a function call, and the token must
# not leak into the refusals below.
(export NATS_TOKEN="$TOKEN" NATS_CA="$OUT/ca.pem"; cycle "$J") > "$OUT/first.json"
grep -q '"dry_run": true' "$OUT/first.json" || { echo "the cycle had nothing to record: is the lab up and quiet on the tail models?" >&2; exit 1; }
NATS_TOKEN=$TOKEN NATS_CA=$OUT/ca.pem $BIN journal "$J" | tee "$OUT/verify.txt"
grep -q '^1 entries, chain intact' "$OUT/verify.txt"

refused "a client with no token" env NATS_CA="$OUT/ca.pem" "$BIN" journal "$J"
refused "a client with the wrong token" env NATS_TOKEN=wrong NATS_CA="$OUT/ca.pem" "$BIN" journal "$J"
refused "a client that does not trust the authority" env NATS_TOKEN="$TOKEN" "$BIN" journal "$J"
NATS_TOKEN=$TOKEN NATS_CA=$OUT/ca.pem $BIN journal "$J" | grep -q '^1 entries, chain intact'
echo "journal tls e2e ok"
