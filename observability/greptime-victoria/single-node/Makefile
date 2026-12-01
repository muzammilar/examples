SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3
CARGO ?= cargo
export LAB_UID := $(shell id -u)
export COMPOSE_PROJECT_NAME := obs-greptime-victoria-single
COMPOSE := docker compose --project-name $(COMPOSE_PROJECT_NAME)
.NOTPARALLEL:
.PHONY: verify-retained retained-case check docker-up infrastructure up driver-control driver-case correctness common-case test status
check: build-comparison-witness build-resource-observer
	$(PYTHON) -m unittest discover -s tests
	$(PYTHON) scripts/prepare.py
	$(COMPOSE) --profile greptime --profile victoria --profile tools config --quiet
	$(COMPOSE) build telemetry-workload
docker-up: check build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" infrastructure PYTHON="$(PYTHON)"
infrastructure: build-comparison-witness
	$(PYTHON) scripts/control.py docker-up
up:
	$(PYTHON) scripts/control.py up
driver-control: build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" driver-case PYTHON="$(PYTHON)"
driver-case:
	$(PYTHON) scripts/control.py driver-control
correctness: build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" common-case PYTHON="$(PYTHON)"
common-case:
	$(PYTHON) scripts/control.py correctness
test: correctness native-correctness
status:
	$(COMPOSE) ps --all

verify-retained: build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" retained-case PYTHON="$(PYTHON)"
retained-case:
	$(PYTHON) scripts/control.py verify-retained

.PHONY: native-control native-case
native-control: build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" native-case PYTHON="$(PYTHON)"
native-case:
	$(PYTHON) scripts/control.py native-control

.PHONY: native-correctness native-full-case
native-correctness: build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" native-full-case PYTHON="$(PYTHON)"
native-full-case:
	$(PYTHON) scripts/control.py native-correctness

.PHONY: down remove docker-down
down: build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" remove PYTHON="$(PYTHON)"
remove:
	$(PYTHON) scripts/control.py down
docker-down:
	$(PYTHON) scripts/control.py docker-down

.PHONY: report
report: guard-comparison-build
	$(CARGO) run --quiet --locked --jobs 1 --manifest-path "$(COMPARISON_MANIFEST)" --target-dir "$(COMPARISON_TARGET)" -- baseline

.PHONY: live-control live-case crash-metrics metrics-fault-case crash-logs logs-fault-case
live-control: build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" live-case PYTHON="$(PYTHON)"
live-case:
	$(PYTHON) scripts/control.py live-control
crash-metrics: build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" metrics-fault-case PYTHON="$(PYTHON)"
metrics-fault-case:
	$(PYTHON) scripts/control.py crash-metrics
crash-logs: build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" logs-fault-case PYTHON="$(PYTHON)"
logs-fault-case:
	$(PYTHON) scripts/control.py crash-logs

.PHONY: recover-witness witness-case
export CASE
recover-witness: build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" witness-case PYTHON="$(PYTHON)"
witness-case:
	$(PYTHON) scripts/control.py recover-witness

.PHONY: test-production
test-production: live-control crash-metrics crash-logs verify-retained

.PHONY: recovery-report
recovery-report: guard-comparison-build
	$(CARGO) run --quiet --locked --jobs 1 --manifest-path "$(COMPARISON_MANIFEST)" --target-dir "$(COMPARISON_TARGET)" -- recovery

.PHONY: batch-screen batch-case query-screen query-case
batch-screen: build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" batch-case PYTHON="$(PYTHON)"
batch-case:
	$(PYTHON) scripts/control.py batch-screen
query-screen: build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" query-case PYTHON="$(PYTHON)"
query-case:
	$(PYTHON) scripts/control.py query-screen

.PHONY: benchmark benchmark-case
benchmark: build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" benchmark-case PYTHON="$(PYTHON)"
benchmark-case:
	$(PYTHON) scripts/control.py benchmark

override COMPARISON_MANIFEST := scripts/comparison-report/Cargo.toml
override COMPARISON_TARGET := .build/comparison-report
export WINDOW
.PHONY: comparison-report resource-report guard-comparison-build check-comparison-report build-comparison-witness check-witness
guard-comparison-build:
	@test ! -L .build && test ! -L "$(COMPARISON_TARGET)" || { echo 'Comparison build paths must be real directories' >&2; exit 1; }
	@test ! -L scripts || { echo 'Report scripts must use the local source directory' >&2; exit 1; }
	@test -L scripts/resource-reducer && test "$$(readlink scripts/resource-reducer)" = ../../../incident-platforms/docker-compose/scripts/resource-reducer || { echo 'Expected the tracked resource reducer link' >&2; exit 1; }
	@test "$$(cd scripts/resource-reducer && pwd -P)" = "$$(cd ../.. && pwd -P)/incident-platforms/docker-compose/scripts/resource-reducer" || { echo 'Resource reducer source escaped its tracked path' >&2; exit 1; }
	@links=$$(find -H scripts/resource-reducer -type l -print -quit) || exit 1; test -z "$$links" || { echo 'Refuse linked resource reducer files' >&2; exit 1; }
	@for directory in scripts/comparison-report "$(COMPARISON_TARGET)"; do \
		if test -d "$$directory"; then \
			links=$$(find "$$directory" -type l -print -quit) || exit 1; \
			test -z "$$links" || { echo 'Report source and build files must be regular' >&2; exit 1; }; \
		fi; \
	done

comparison-report: guard-comparison-build
	$(CARGO) run --quiet --locked --jobs 1 --manifest-path "$(COMPARISON_MANIFEST)" --target-dir "$(COMPARISON_TARGET)" -- comparison

resource-report: guard-comparison-build
	@test -n "$${WINDOW:-}" || { echo 'Set WINDOW to a retained Docker resource journal' >&2; exit 1; }
	@$(CARGO) run --quiet --locked --jobs 1 --manifest-path "$(COMPARISON_MANIFEST)" --target-dir "$(COMPARISON_TARGET)" -- resources "$$WINDOW"

check-comparison-report: guard-comparison-build
	$(CARGO) fmt --manifest-path "$(COMPARISON_MANIFEST)" -- --check
	$(CARGO) test --locked --jobs 1 --manifest-path "$(COMPARISON_MANIFEST)" --target-dir "$(COMPARISON_TARGET)"
	$(CARGO) clippy --locked --jobs 1 --manifest-path "$(COMPARISON_MANIFEST)" --target-dir "$(COMPARISON_TARGET)" --all-targets -- -D warnings

build-comparison-witness: guard-comparison-build
	$(CARGO) build --locked --jobs 1 --manifest-path "$(COMPARISON_MANIFEST)" --target-dir "$(COMPARISON_TARGET)"

check-witness: build-comparison-witness
	$(PYTHON) -m unittest discover -s tests

driver-control driver-case correctness common-case verify-retained retained-case \
native-control native-case native-correctness native-full-case down remove docker-down \
live-control live-case crash-metrics metrics-fault-case crash-logs logs-fault-case \
recover-witness witness-case batch-screen batch-case query-screen query-case benchmark benchmark-case: build-comparison-witness

# This example owns its native resource collector and all generated artifacts.
override OBSERVER_MANIFEST := scripts/resource-observer/Cargo.toml
override OBSERVER_BUILD := .build/resource-observer
.PHONY: guard-resource-observer build-resource-observer check-resource-observer
guard-resource-observer:
	@test -d scripts && test ! -L scripts && test ! -L scripts/resource-observer && test ! -L .build && test ! -L "$(OBSERVER_BUILD)" || { echo 'Refuse linked resource observer ancestry' >&2; exit 1; }
	@for directory in scripts/resource-observer "$(OBSERVER_BUILD)"; do \
	  if test -d "$$directory"; then \
	    links=$$(find "$$directory" -type l -print -quit) || exit 1; \
	    test -z "$$links" || { echo 'Refuse linked observer inputs' >&2; exit 1; }; \
	  fi; \
	done
build-resource-observer: guard-resource-observer
	$(CARGO) build --locked --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_BUILD)"
check-resource-observer: build-resource-observer build-comparison-witness
	$(CARGO) fmt --manifest-path "$(OBSERVER_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_BUILD)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_BUILD)" --all-targets -- -D warnings
	COMPARISON_OBSERVER_REQUIRED=1 PYTHONDONTWRITEBYTECODE=1 $(PYTHON) -m unittest discover -s tests -p test_resource_observer.py
