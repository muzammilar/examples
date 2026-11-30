SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
CARGO ?= cargo
export CARGO_HOME := $(CURDIR)/.build/cargo-home
export CARGO_TARGET_DIR := $(CURDIR)/.build/controller
export CARGO_BUILD_JOBS := 2
export ROWS ?= 100000
export BATCH_SIZE ?= 128
export RUN
MANIFEST := deployment-controller/Cargo.toml
CONTROLLER := $(CARGO_TARGET_DIR)/release/slatedb-kubernetes-controller
.NOTPARALLEL:
.PHONY: prepare-build controller check format-check lint kind-up up test benchmark smoke failover backend-restart down kind-down status test-production reconcile-pre-input report replay
prepare-build:
	@test ! -L .build && { test ! -e .build || test -d .build; } || { echo 'Build parent must be a real example-owned directory'; exit 1; }
	@mkdir -p .build
	@test "$$(cd .build && pwd -P)" = "$$(pwd -P)/.build" && test ! -L .build/controller && test ! -L .build/cargo-home || { echo 'Build/cache path escaped owned space'; exit 1; }
	@sh deployment-controller/scripts/build-guard.sh
controller: prepare-build
	$(CARGO) build --locked --manifest-path $(MANIFEST) --release --bin slatedb-kubernetes-controller
format-check: prepare-build
	$(CARGO) fmt --manifest-path $(MANIFEST) -- --check
lint: prepare-build
	$(CARGO) clippy --locked --manifest-path $(MANIFEST) --all-targets -- -D warnings
check: prepare-build format-check lint
	$(CARGO) test --locked --manifest-path $(MANIFEST) -- --test-threads=2
kind-up up test benchmark smoke failover backend-restart down kind-down status reconcile-pre-input report replay: controller
	$(CONTROLLER) $@
test-production:
	$(MAKE) test
	$(MAKE) failover
	$(MAKE) backend-restart
	$(MAKE) test
