SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
CARGO ?= cargo
MANIFEST := deployment-controller/Cargo.toml
export CARGO_TARGET_DIR := $(CURDIR)/.build/controller-target
export CARGO_HOME := $(abspath ../..)/.build/cargo-home
CONTROLLER := $(CARGO_TARGET_DIR)/debug/ozone-single-node-controller
export LAB_UID := $(shell id -u)
.NOTPARALLEL:
.PHONY: docker-up up test down docker-down status controller
docker-up up test down docker-down status: controller
	$(CONTROLLER) $@

controller:
	sh deployment-controller/scripts/build-guard.sh
	$(CARGO) build --locked --manifest-path $(MANIFEST)

.PHONY: check
check:
	sh deployment-controller/scripts/build-guard.sh
	$(CARGO) fmt --manifest-path $(MANIFEST) --check
	$(CARGO) test --locked --manifest-path $(MANIFEST)
	$(CARGO) clippy --locked --manifest-path $(MANIFEST) -- -D warnings
