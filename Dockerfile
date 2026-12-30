# The tokengrid command as a small non-root image.
# Base images are pinned by digest; Dependabot proposes the updates.
FROM rust:1.100-slim-bookworm@sha256:47145dcd375f5f2a29b245a79009b5a341c6001cf42e9bff5f5e5ab9f4abf16a AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml deny.toml ./
COPY crates crates
RUN cargo build --release --locked -p tokengrid

FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f
COPY --from=build /src/target/release/tokengrid /tokengrid
USER 65532:65532
ENTRYPOINT ["/tokengrid"]
