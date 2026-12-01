SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3
export LAB_UID := $(shell id -u)
export COMPOSE_PROJECT_NAME := obs-three-signal-incident
COMPOSE := docker compose --project-name $(COMPOSE_PROJECT_NAME)
.NOTPARALLEL:
.PHONY: check
check: build-resource-observer build-evidence
	$(PYTHON) -m unittest discover -s tests
	$(PYTHON) scripts/prepare.py
	$(COMPOSE) --profile greptime --profile victoria --profile grafana --profile tools config --quiet
	$(COMPOSE) build incident-workload

.PHONY: docker-up up driver-control status
docker-up: check
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" --three-signal "$$(pwd -P)" -- infrastructure PYTHON="$(PYTHON)"
up: build-evidence
	$(PYTHON) scripts/control.py up
driver-control: build-evidence build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" --three-signal "$$(pwd -P)" -- driver-case PYTHON="$(PYTHON)"
status:
	$(PYTHON) scripts/control.py status

.PHONY: infrastructure driver-case
infrastructure: build-evidence
	$(PYTHON) scripts/control.py docker-up
driver-case: build-evidence
	$(PYTHON) scripts/control.py driver-control

.PHONY: resume-control resume-case
export CASE BACKEND
resume-control: build-evidence build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" --three-signal "$$(pwd -P)" -- resume-case PYTHON="$(PYTHON)"
resume-case: build-evidence
	$(PYTHON) scripts/control.py resume-control

.PHONY: diagnose-projection projection-case
diagnose-projection: build-evidence build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" --three-signal "$$(pwd -P)" -- projection-case PYTHON="$(PYTHON)"
projection-case: build-evidence
	$(PYTHON) scripts/control.py diagnose-projection

.PHONY: test test-case correctness correctness-case collector-crash collector-case verify-retained retained-case
test: build-evidence build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" --three-signal "$$(pwd -P)" -- test-case PYTHON="$(PYTHON)"
test-case: build-evidence
	$(PYTHON) scripts/control.py test
correctness: build-evidence build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" --three-signal "$$(pwd -P)" -- correctness-case PYTHON="$(PYTHON)"
correctness-case: build-evidence
	$(PYTHON) scripts/control.py correctness
collector-crash: build-evidence build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" --three-signal "$$(pwd -P)" -- collector-case PYTHON="$(PYTHON)"
collector-case: build-evidence
	$(PYTHON) scripts/control.py collector-crash
verify-retained: build-evidence build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" --three-signal "$$(pwd -P)" -- retained-case PYTHON="$(PYTHON)"
retained-case: build-evidence
	$(PYTHON) scripts/control.py verify-retained

.PHONY: down remove docker-down
down: build-evidence build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" --three-signal "$$(pwd -P)" -- remove PYTHON="$(PYTHON)"
remove: build-evidence
	$(PYTHON) scripts/control.py down
docker-down: build-evidence
	$(PYTHON) scripts/control.py docker-down

.PHONY: resume-experiment resume-experiment-case
resume-experiment: build-evidence build-resource-observer
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" --three-signal "$$(pwd -P)" -- resume-experiment-case PYTHON="$(PYTHON)"
resume-experiment-case: build-evidence
	$(PYTHON) scripts/control.py resume-experiment

.PHONY: test-production report
# Contract failures halt qualification; collector-crash remains independently runnable.
test-production: test collector-crash
report: guard-report-build
	@$(CARGO) run --quiet --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)" -- "$$CASE"

CARGO ?= cargo
override REPORT_MANIFEST := scripts/case-report/Cargo.toml
override REPORT_TARGET := .build/case-report
override RESOURCE_FILTER_DEFINED := $(if $(filter undefined,$(origin PHASE_PREFIX)),no,yes)
export WINDOW PHASE_PREFIX
.PHONY: guard-report-build check-report guard-resource-build resource-report
guard-report-build: guard-resource-build
	@test ! -L scripts && test ! -L scripts/case-report || { echo "Linked checker source" >&2; exit 1; }
	@links=$$(find scripts/case-report -type l -print -quit) || exit 1; test -z "$$links" || { echo "Linked checker source input" >&2; exit 1; }
	@test ! -L .build && test ! -L "$(REPORT_TARGET)" || { echo 'Report build paths must be real directories' >&2; exit 1; }
	@if test -d "$(REPORT_TARGET)"; then \
	  links=$$(find "$(REPORT_TARGET)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Report build contains a linked path' >&2; exit 1; }; \
	fi
check-report: guard-report-build
	$(CARGO) fmt --manifest-path "$(REPORT_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)" --all-targets -- -D warnings

guard-resource-build:
	@test ! -L scripts && test -L scripts/resource-reducer && test "$$(readlink scripts/resource-reducer)" = ../../../incident-platforms/docker-compose/scripts/resource-reducer || { echo 'Expected the tracked resource reducer link' >&2; exit 1; }
	@test "$$(cd scripts/resource-reducer && pwd -P)" = "$$(cd ../.. && pwd -P)/incident-platforms/docker-compose/scripts/resource-reducer" || { echo 'Resource reducer source escaped its tracked path' >&2; exit 1; }
	@links=$$(find -H scripts/resource-reducer -type l -print -quit) || exit 1; test -z "$$links" || { echo 'Refuse linked resource reducer files' >&2; exit 1; }

resource-report: build-evidence
	@test -n "$$WINDOW" || { echo 'Set WINDOW to a retained Docker resource journal' >&2; exit 1; }
	@set -- "$$WINDOW"; if test "$(RESOURCE_FILTER_DEFINED)" = yes; then set -- "$$@" "$$PHASE_PREFIX"; fi; \
	$(PYTHON) scripts/retained_evidence.py "$$@"

.PHONY: preserve-stop
preserve-stop: build-evidence
	$(PYTHON) scripts/control.py preserve-stop

.PHONY: loki-retained-recheck loki-retained-case
loki-retained-recheck: build-resource-observer build-evidence
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" --three-signal "$$(pwd -P)" -- loki-retained-case PYTHON="$(PYTHON)"
loki-retained-case: build-evidence
	$(PYTHON) scripts/loki_retained.py

.PHONY: loki-window-recheck loki-window-case
loki-window-recheck: build-resource-observer build-evidence
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" --three-signal "$$(pwd -P)" -- loki-window-case PYTHON="$(PYTHON)"
loki-window-case: build-evidence
	$(PYTHON) scripts/loki_retained.py --read-window-168h

.PHONY: build-evidence check-evidence
build-evidence: guard-report-build
	@$(CARGO) build --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)" >&2
	@$(PYTHON) -c 'import sys; sys.path.insert(0, "scripts"); import retained_evidence; retained_evidence.preflight()'
check-evidence: check-report build-evidence
	$(PYTHON) -m unittest discover -s tests

# The tracked collector source is built locally; no sibling state or Makefile runs.
override OBSERVER_MANIFEST := scripts/resource-observer/Cargo.toml
override OBSERVER_BUILD := .build/resource-observer
.PHONY: guard-resource-observer build-resource-observer check-resource-observer
guard-resource-observer:
	@test -d scripts && test ! -L scripts && test -L scripts/resource-observer && test "$$(readlink scripts/resource-observer)" = ../../../greptime-victoria/single-node/scripts/resource-observer || { echo 'Expected tracked observer source link' >&2; exit 1; }
	@test "$$(cd scripts/resource-observer && pwd -P)" = "$$(cd ../.. && pwd -P)/greptime-victoria/single-node/scripts/resource-observer" || { echo 'Observer source escaped checkout' >&2; exit 1; }
	@links=$$(find -H scripts/resource-observer -type l -print -quit) || exit 1; test -z "$$links" || { echo 'Linked observer source input' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(OBSERVER_BUILD)" || { echo 'Linked observer build path' >&2; exit 1; }
	@if test -d "$(OBSERVER_BUILD)"; then links=$$(find "$(OBSERVER_BUILD)" -type l -print -quit) || exit 1; test -z "$$links" || { echo 'Linked observer build input' >&2; exit 1; }; fi
build-resource-observer: guard-resource-observer
	$(CARGO) build --locked --offline --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_BUILD)"
check-resource-observer: build-resource-observer check-report
	$(CARGO) fmt --manifest-path "$(OBSERVER_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_BUILD)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_BUILD)" --all-targets -- -D warnings
	PYTHONDONTWRITEBYTECODE=1 $(PYTHON) -m unittest discover -s tests -p test_resource_observer.py
