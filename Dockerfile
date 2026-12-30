# The tokengrid command as a small non-root image.
FROM rust:1.95-slim-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml deny.toml ./
COPY crates crates
RUN cargo build --release --locked -p tokengrid

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /src/target/release/tokengrid /tokengrid
USER 65532:65532
ENTRYPOINT ["/tokengrid"]
