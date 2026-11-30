SHELL := /bin/sh
ROOT := $(abspath ../..)
export EXAMPLES_LOAD_DOTENV := 0
export CARGO_BUILD_JOBS := 1
export CARGO_TARGET_DIR := $(abspath ../.build/target)
export CARGO_PROFILE_DEV_DEBUG := 0
NIX := cd "$(ROOT)" && nix develop --offline --command
MANIFEST := object-storage/s3-workload/Cargo.toml
.PHONY: check test fmt
check:
	$(NIX) cargo check --locked --offline --manifest-path $(MANIFEST)
test:
	$(NIX) cargo test --locked --offline --manifest-path $(MANIFEST)
fmt:
	$(NIX) cargo fmt --manifest-path $(MANIFEST) -- --check
