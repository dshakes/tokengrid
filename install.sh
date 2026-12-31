#!/bin/sh
# Installs the tokengrid binary from the GitHub release for this machine.
#   curl -fsSL https://raw.githubusercontent.com/dshakes/tokengrid/main/install.sh | sh
# TOKENGRID_VERSION picks a release (default: the latest), TOKENGRID_BIN the directory
# (default: ~/.local/bin). The download is checked against the release's sha256sums.txt.
set -eu
REPO=dshakes/tokengrid
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) TARGET=x86_64-unknown-linux-gnu ;;
  Linux-aarch64 | Linux-arm64) TARGET=aarch64-unknown-linux-gnu ;;
  Darwin-arm64) TARGET=aarch64-apple-darwin ;;
  Darwin-x86_64) TARGET=x86_64-apple-darwin ;;
  *) echo "no prebuilt tokengrid for $(uname -s) $(uname -m); use: cargo install --git https://github.com/$REPO tokengrid" >&2; exit 1 ;;
esac
VERSION="${TOKENGRID_VERSION:-latest}"
if [ "$VERSION" = latest ]; then BASE="https://github.com/$REPO/releases/latest/download"; else BASE="https://github.com/$REPO/releases/download/$VERSION"; fi
BIN="${TOKENGRID_BIN:-$HOME/.local/bin}"
FILE="tokengrid-$TARGET.tar.gz"
TMP="$(mktemp -d)"
trap 'rm -r "$TMP"' EXIT
curl -fsSL "$BASE/$FILE" -o "$TMP/$FILE"
curl -fsSL "$BASE/sha256sums.txt" -o "$TMP/sha256sums.txt"
if command -v cosign >/dev/null 2>&1; then
  curl -fsSL "$BASE/sha256sums.txt.cosign.bundle" -o "$TMP/sums.bundle"
  cosign verify-blob "$TMP/sha256sums.txt" --bundle "$TMP/sums.bundle" \
    --certificate-identity-regexp "^https://github.com/$REPO/\.github/workflows/release\.yml@refs/tags/v" \
    --certificate-oidc-issuer https://token.actions.githubusercontent.com >/dev/null 2>&1 \
    || { echo "sha256sums.txt is not signed by this repository's release workflow: refusing to install" >&2; exit 1; }
else
  echo "cosign not found: checking the sha256 only, not the signature on it"
fi
WANT="$(grep " $FILE\$" "$TMP/sha256sums.txt" | cut -d' ' -f1)"
if command -v sha256sum >/dev/null 2>&1; then GOT="$(sha256sum "$TMP/$FILE" | cut -d' ' -f1)"; else GOT="$(shasum -a 256 "$TMP/$FILE" | cut -d' ' -f1)"; fi
[ -n "$WANT" ] && [ "$WANT" = "$GOT" ] || { echo "checksum mismatch for $FILE: refusing to install" >&2; exit 1; }
tar -xzf "$TMP/$FILE" -C "$TMP"
mkdir -p "$BIN"
install -m 755 "$TMP/tokengrid" "$BIN/tokengrid"
echo "installed $("$BIN/tokengrid" --version) to $BIN/tokengrid"
case ":$PATH:" in *":$BIN:"*) ;; *) echo "add $BIN to your PATH, then run: tokengrid start" ;; esac
