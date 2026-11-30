FROM rust:1.98.1-slim-bookworm@sha256:ff521445a372125ed4f76e1453a1f8098f2d05332d1601d30db1c1f62757e730 AS build
ENV CARGO_BUILD_JOBS=1 CARGO_PROFILE_RELEASE_DEBUG=0
WORKDIR /workload
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY tests ./tests
RUN cargo test --locked && cargo build --locked --release

FROM debian:12.12-slim@sha256:d5d3f9c23164ea16f31852f95bd5959aad1c5e854332fe00f7b3a20fcc9f635c
WORKDIR /app
COPY --from=build /workload/target/release/s3-workload /app/s3-workload
ENTRYPOINT ["/app/s3-workload"]
