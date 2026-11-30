SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
CARGO ?= cargo
MANIFEST := deployment-controller/Cargo.toml
export CARGO_TARGET_DIR := $(CURDIR)/.build/controller-target
export CARGO_HOME := $(abspath ../..)/.build/cargo-home
export CARGO_BUILD_JOBS := 2
CONTROLLER := $(CARGO_TARGET_DIR)/debug/pinot-kubernetes-controller
export LAB_UID := $(shell id -u)
export ROWS ?= 100000
export SMALL_ROWS ?= 1000
export REPEATS ?= 3
.NOTPARALLEL:
.PHONY: controller check build kind-up up test benchmark failover down kind-down status test-production report historical-replay finish-tasks finish-bootstrap
controller:
	sh deployment-controller/scripts/build-guard.sh
	$(CARGO) build --locked --manifest-path $(MANIFEST)
check:
	sh deployment-controller/scripts/build-guard.sh
	$(CARGO) fmt --manifest-path $(MANIFEST) --check
	$(CARGO) test --locked --manifest-path $(MANIFEST)
	$(CARGO) clippy --locked --all-targets --manifest-path $(MANIFEST) -- -D warnings
build kind-up up test benchmark failover down kind-down status report historical-replay finish-tasks finish-bootstrap: controller
	$(CONTROLLER) $@
test-production:
	$(MAKE) test
	$(MAKE) failover
	$(MAKE) test
