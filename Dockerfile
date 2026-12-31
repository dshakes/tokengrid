# The tokengrid command as a small non-root image.
# Base images are pinned by digest; Dependabot proposes the updates.
# Built for the image's platform by cross-compiling on the builder's own, so the arm64
# image needs no emulation.
FROM --platform=$BUILDPLATFORM rust:1.95-slim-bookworm@sha256:d7482085ff5b415f84dba5647ae71606650bdef00db7aeb69f4b3d170c3e4082 AS build
ARG TARGETARCH
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml deny.toml ./
COPY crates crates
RUN T="$(case "$TARGETARCH" in arm64) echo aarch64 ;; *) echo x86_64 ;; esac)" \
 && rustup target add "$T-unknown-linux-gnu" \
 && { [ "$(uname -m)" = "$T" ] || { apt-get update \
      && apt-get install -y --no-install-recommends "gcc-$(echo "$T" | tr _ -)-linux-gnu" "libc6-dev-$TARGETARCH-cross" \
      && rm -rf /var/lib/apt/lists/*; }; } \
 && env "CARGO_TARGET_$(echo "$T" | tr a-z A-Z)_UNKNOWN_LINUX_GNU_LINKER=$T-linux-gnu-gcc" \
      cargo build --release --locked -p tokengrid --target "$T-unknown-linux-gnu" \
 && cp "target/$T-unknown-linux-gnu/release/tokengrid" /tokengrid

FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f
COPY --from=build /tokengrid /tokengrid
USER 65532:65532
ENTRYPOINT ["/tokengrid"]
