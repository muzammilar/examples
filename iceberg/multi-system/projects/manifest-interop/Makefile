# Project entry points; infrastructure belongs to the enclosing lab.
LAB_DIR := $(abspath $(dir $(lastword $(MAKEFILE_LIST)))/../..)
.DEFAULT_GOAL := help
.NOTPARALLEL:
.PHONY: help docker-up up test down docker-down check-controls
help:
	@echo "Iceberg manifest interoperability: make docker-up up test down docker-down (separate invocations)"
docker-up:
	$(MAKE) -C "$(LAB_DIR)" docker-up
up:
	$(MAKE) -C "$(LAB_DIR)" up
test:
	$(MAKE) -C "$(LAB_DIR)" manifest-io
down:
	$(MAKE) -C "$(LAB_DIR)" down
docker-down:
	$(MAKE) -C "$(LAB_DIR)" docker-down
check-controls: check-probe-replay
	$(MAKE) -C "$(LAB_DIR)" recovery-unit-test

PYTHON ?= python3
CMAKE ?= cmake
override PROBE_BUILD := .build/probe-replay
CASE ?=
export CASE
.PHONY: guard-probe-build build-probe-replay check-probe-replay replay-probe
guard-probe-build:
	@test ! -L .build && test ! -L "$(PROBE_BUILD)" || { echo 'Refuse a symlinked probe build path'; exit 1; }
	@links=$$(find probe-replay -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Probe source contains a linked path'; exit 1; }
	@if [ -d "$(PROBE_BUILD)" ]; then \
	  links=$$(find "$(PROBE_BUILD)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Probe build contains a linked path'; exit 1; }; \
	fi
build-probe-replay: guard-probe-build
	$(CMAKE) -S probe-replay -B "$(PROBE_BUILD)" -DBUILD_TESTING=ON
	$(CMAKE) --build "$(PROBE_BUILD)" --parallel 1
check-probe-replay: build-probe-replay
	ctest --test-dir "$(PROBE_BUILD)" --output-on-failure
	LAB_PROFILE=historical LAB_VARIANT= PYTHONDONTWRITEBYTECODE=1 MANIFEST_NATIVE_TEST=1 PYTHONPATH="$(LAB_DIR)/scripts:$(CURDIR)/scripts:$(CURDIR)/tests" $(PYTHON) -m unittest test_manifest_control -v
replay-probe: guard-probe-build
	@test -n "$$CASE" || { echo 'Set CASE to a saved manifest-I/O case directory'; exit 1; }
	@test -x "$(PROBE_BUILD)/manifest-probe-replay" || { echo 'Run make build-probe-replay first'; exit 1; }
	@"$(PROBE_BUILD)/manifest-probe-replay" "$$CASE"
