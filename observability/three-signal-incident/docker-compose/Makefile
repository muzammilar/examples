SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3
export LAB_UID := $(shell id -u)
export COMPOSE_PROJECT_NAME := obs-three-signal-incident
COMPOSE := docker compose --project-name $(COMPOSE_PROJECT_NAME)
.NOTPARALLEL:
.PHONY: check
check:
	$(PYTHON) -m unittest discover -s tests
	$(PYTHON) scripts/prepare.py
	$(COMPOSE) --profile greptime --profile victoria --profile grafana --profile tools config --quiet
	$(COMPOSE) build incident-workload

.PHONY: docker-up up driver-control status
docker-up: check
	$(PYTHON) scripts/observe.py infrastructure PYTHON=$(PYTHON)
up:
	$(PYTHON) scripts/control.py up
driver-control:
	$(PYTHON) scripts/observe.py driver-case PYTHON=$(PYTHON)
status:
	$(PYTHON) scripts/control.py status

.PHONY: infrastructure driver-case
infrastructure:
	$(PYTHON) scripts/control.py docker-up
driver-case:
	$(PYTHON) scripts/control.py driver-control

.PHONY: resume-control resume-case
export CASE BACKEND
resume-control:
	$(PYTHON) scripts/observe.py resume-case PYTHON=$(PYTHON)
resume-case:
	$(PYTHON) scripts/control.py resume-control

.PHONY: diagnose-projection projection-case
diagnose-projection:
	$(PYTHON) scripts/observe.py projection-case PYTHON=$(PYTHON)
projection-case:
	$(PYTHON) scripts/control.py diagnose-projection

.PHONY: test test-case correctness correctness-case collector-crash collector-case verify-retained retained-case
test:
	$(PYTHON) scripts/observe.py test-case PYTHON=$(PYTHON)
test-case:
	$(PYTHON) scripts/control.py test
correctness:
	$(PYTHON) scripts/observe.py correctness-case PYTHON=$(PYTHON)
correctness-case:
	$(PYTHON) scripts/control.py correctness
collector-crash:
	$(PYTHON) scripts/observe.py collector-case PYTHON=$(PYTHON)
collector-case:
	$(PYTHON) scripts/control.py collector-crash
verify-retained:
	$(PYTHON) scripts/observe.py retained-case PYTHON=$(PYTHON)
retained-case:
	$(PYTHON) scripts/control.py verify-retained

.PHONY: down remove docker-down
down:
	$(PYTHON) scripts/observe.py remove PYTHON=$(PYTHON)
remove:
	$(PYTHON) scripts/control.py down
docker-down:
	$(PYTHON) scripts/control.py docker-down

.PHONY: resume-experiment resume-experiment-case
resume-experiment:
	$(PYTHON) scripts/observe.py resume-experiment-case PYTHON=$(PYTHON)
resume-experiment-case:
	$(PYTHON) scripts/control.py resume-experiment

.PHONY: test-production report
# Contract failures halt qualification; collector-crash remains independently runnable.
test-production: test collector-crash
report: guard-report-build
	@$(CARGO) run --quiet --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)" -- "$$CASE"

CARGO ?= cargo
override REPORT_MANIFEST := scripts/case-report/Cargo.toml
override REPORT_TARGET := .build/case-report
override RESOURCE_MANIFEST := scripts/resource-reducer/Cargo.toml
override RESOURCE_TARGET := .build/resource-reducer
override RESOURCE_FILTER_DEFINED := $(if $(filter undefined,$(origin PHASE_PREFIX)),no,yes)
export WINDOW PHASE_PREFIX
.PHONY: guard-report-build check-report guard-resource-build resource-report
guard-report-build:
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
	@test ! -L .build && test ! -L "$(RESOURCE_TARGET)" || { echo 'Resource build paths must be real directories' >&2; exit 1; }
	@test ! -L scripts && test -L scripts/resource-reducer && test "$$(readlink scripts/resource-reducer)" = ../../../incident-platforms/docker-compose/scripts/resource-reducer || { echo 'Expected the tracked resource reducer link' >&2; exit 1; }
	@test "$$(cd scripts/resource-reducer && pwd -P)" = "$$(cd ../.. && pwd -P)/incident-platforms/docker-compose/scripts/resource-reducer" || { echo 'Resource reducer source escaped its tracked path' >&2; exit 1; }
	@links=$$(find -H scripts/resource-reducer -type l -print -quit) || exit 1; test -z "$$links" || { echo 'Refuse linked resource reducer files' >&2; exit 1; }
	@if test -d "$(RESOURCE_TARGET)"; then \
	  links=$$(find "$(RESOURCE_TARGET)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Resource build contains a linked path' >&2; exit 1; }; \
	fi

resource-report: guard-resource-build
	@test -n "$$WINDOW" || { echo 'Set WINDOW to a retained Docker resource journal' >&2; exit 1; }
	@set -- "$$WINDOW"; if test "$(RESOURCE_FILTER_DEFINED)" = yes; then set -- "$$@" "$$PHASE_PREFIX"; fi; \
	$(CARGO) run --quiet --locked --offline --jobs 1 --manifest-path "$(RESOURCE_MANIFEST)" --target-dir "$(RESOURCE_TARGET)" -- "$$@"

.PHONY: preserve-stop
preserve-stop:
	$(PYTHON) scripts/control.py preserve-stop

.PHONY: loki-retained-recheck loki-retained-case
loki-retained-recheck:
	$(PYTHON) scripts/observe.py loki-retained-case PYTHON=$(PYTHON)
loki-retained-case:
	$(PYTHON) scripts/loki_retained.py

.PHONY: loki-window-recheck loki-window-case
loki-window-recheck:
	$(PYTHON) scripts/observe.py loki-window-case PYTHON=$(PYTHON)
loki-window-case:
	$(PYTHON) scripts/loki_retained.py --read-window-168h
