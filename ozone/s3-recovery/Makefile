SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
CARGO ?= cargo
MANIFEST := deployment-controller/Cargo.toml
export CARGO_TARGET_DIR := $(CURDIR)/.build/controller-target
export CARGO_HOME := $(abspath ../..)/.build/cargo-home
export CARGO_BUILD_JOBS := 2
CONTROLLER := $(CARGO_TARGET_DIR)/debug/ozone-recovery-controller
export LAB_UID := $(shell id -u)
export OBJECTS ?= 512
export CONTROL_OBJECTS ?= 32
export PAYLOAD_BYTES ?= 262144
.NOTPARALLEL:
.PHONY: controller check docker-up up test down docker-down status preserve-stop om-failover datanode-loss replica-check rolling-restart report historical-replay cli test-production finish-tasks recover-direct-memory reconfigure-before-input
controller:
	sh deployment-controller/scripts/build-guard.sh
	$(CARGO) build --locked --manifest-path $(MANIFEST)
check:
	sh deployment-controller/scripts/build-guard.sh
	$(CARGO) fmt --manifest-path $(MANIFEST) --check
	$(CARGO) test --locked --manifest-path $(MANIFEST)
	$(CARGO) clippy --locked --manifest-path $(MANIFEST) --all-targets -- -D warnings
docker-up up test down docker-down status preserve-stop om-failover datanode-loss replica-check rolling-restart report historical-replay cli finish-tasks recover-direct-memory reconfigure-before-input: controller
	$(CONTROLLER) $@
test-production:
	$(MAKE) test
	$(MAKE) om-failover
	$(MAKE) datanode-loss
	$(MAKE) test
	$(MAKE) replica-check
