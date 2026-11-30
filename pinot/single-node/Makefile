SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
CARGO ?= cargo
REPO_ROOT := $(abspath ../..)
export CARGO_HOME := $(REPO_ROOT)/.build/cargo-home
export CARGO_TARGET_DIR := $(CURDIR)/.build/controller-target
.NOTPARALLEL:
.PHONY: docker-up up test down docker-down status project check
docker-up up test down docker-down status project:
	sh deployment-controller/scripts/build-guard.sh
	$(CARGO) run --quiet --locked --manifest-path deployment-controller/Cargo.toml -- $@
check:
	sh deployment-controller/scripts/build-guard.sh
	$(CARGO) fmt --manifest-path deployment-controller/Cargo.toml --check
	$(CARGO) test --locked --manifest-path deployment-controller/Cargo.toml
	$(CARGO) clippy --locked --manifest-path deployment-controller/Cargo.toml --all-targets -- -D warnings
