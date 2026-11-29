FROM rust:1.100.0-slim-bookworm@sha256:bb875b0f8ce726053e259034848c471840e96bfe591fd52556178ae9a05e6126 AS toolchain
RUN apt-get update && apt-get install -y --no-install-recommends build-essential cmake pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*
RUN rustup component add rustfmt clippy
FROM toolchain AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock Dockerfile .dockerignore ./
COPY src ./src
RUN cargo fmt --check
RUN --mount=type=cache,id=examples-object-rust-registry,target=/usr/local/cargo/registry --mount=type=cache,id=examples-object-rust-target,target=/src/target cargo clean --release -p ozone-object-workload && CARGO_BUILD_JOBS=2 cargo test --release --locked && CARGO_BUILD_JOBS=2 cargo clippy --release --locked -- -D warnings && CARGO_BUILD_JOBS=2 cargo build --release --locked && cp target/release/ozone-object-workload /workload && sha256sum Cargo.toml Cargo.lock Dockerfile .dockerignore src/*.rs > /source.sha256
FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
COPY --from=build /workload /workload
COPY --from=build /source.sha256 /source.sha256
COPY --from=build /etc/ssl/certs /etc/ssl/certs
USER 10001:10001
ENTRYPOINT ["/workload"]
