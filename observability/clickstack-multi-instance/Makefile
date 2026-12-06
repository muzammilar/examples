SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3.13
CARGO ?= cargo
export LAB_UID := $(shell id -u)
export COMPOSE_PROJECT_NAME := obs-clickstack-multi-instance
export EXPERIMENT_COTENANCY ?= Isolated ClickStack multi-instance lab on a shared Docker VM; record other host activity explicitly.
.NOTPARALLEL:
.PHONY: check docker-up up test failover-app failover-collector down docker-down preserve-stop status
check: build-case-gate
	$(PYTHON) scripts/prepare.py
	$(PYTHON) -m unittest discover -s tests -v
	$(PYTHON) scripts/lab.py check
docker-up: check
	$(PYTHON) scripts/lab.py docker-up
up test full failover-app failover-collector failover-metadata query-failover: build-case-gate
	"$(OBSERVER_BUILD)/debug/incident-resource-observer" $@-case PYTHON=$(PYTHON)
.PHONY: up-case test-case full-case failover-app-case failover-collector-case query-failover-case
up-case test-case full-case failover-app-case failover-collector-case failover-metadata-case query-failover-case: build-case-gate
	$(PYTHON) scripts/lab.py $(patsubst %-case,%,$@)
down docker-down preserve-stop: build-case-gate
down docker-down preserve-stop status:
	$(PYTHON) scripts/lab.py $@

.PHONY: test-production full query-failover
test-production:
	$(MAKE) test
	$(MAKE) full
	$(MAKE) failover-app
	$(MAKE) query-failover
	$(MAKE) failover-metadata
	$(MAKE) failover-collector

.PHONY: failover-metadata failover-metadata-case

export CASE RESOURCE
override REPORT_MANIFEST := scripts/case-report/Cargo.toml
override REPORT_BUILD := .build/case-report
.PHONY: report check-report guard-report-build
guard-report-build:
	@test ! -L .build && test ! -L "$(REPORT_BUILD)" || { echo 'Report build paths must be real directories' >&2; exit 1; }
	@test ! -L scripts || { echo 'Report scripts must use the local source directory' >&2; exit 1; }
	@test -L scripts/resource-reducer && test "$$(readlink scripts/resource-reducer)" = ../../incident-platforms/docker-compose/scripts/resource-reducer || { echo 'Expected tracked resource reducer link' >&2; exit 1; }
	@test "$$(cd scripts/resource-reducer && pwd -P)" = "$$(cd .. && pwd -P)/incident-platforms/docker-compose/scripts/resource-reducer" || { echo 'Resource reducer source escaped its tracked path' >&2; exit 1; }
	@links=$$(find -H scripts/resource-reducer -type l -print -quit) || exit 1; test -z "$$links" || { echo 'Resource reducer contains a linked file' >&2; exit 1; }
	@for directory in scripts/case-report "$(REPORT_BUILD)"; do \
		if test -d "$$directory"; then \
			links=$$(find "$$directory" -type l -print -quit) || exit 1; \
			test -z "$$links" || { echo 'Report source and build files must be regular' >&2; exit 1; }; \
		fi; \
	done

report: guard-report-build
	@test -n "$$CASE" && test -n "$$RESOURCE" || { echo 'Set CASE and RESOURCE to the saved case ID and resource capture' >&2; exit 1; }
	$(CARGO) run --locked --quiet --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_BUILD)" -- "$$CASE" "$$RESOURCE"

check-report: guard-report-build
	$(CARGO) fmt --manifest-path "$(REPORT_MANIFEST)" -- --check
	$(CARGO) test --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_BUILD)"
	$(CARGO) clippy --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_BUILD)" --all-targets -- -D warnings

.PHONY: build-case-gate check-case-gate
build-case-gate: guard-report-build
	$(CARGO) build --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_BUILD)"
	$(PYTHON) -c 'import sys; sys.path.insert(0, "scripts"); from case_gate import preflight; preflight()'
check-case-gate: build-case-gate check-report
	$(PYTHON) -m unittest discover -s tests -v

# Materialize the tracked stateless observer source; own Cargo build and results.
override OBSERVER_MANIFEST := .build/resource-observer-source/Cargo.toml
override OBSERVER_BUILD := .build/resource-observer
.PHONY: prepare-resource-observer build-resource-observer check-resource-observer
prepare-resource-observer:
	sh scripts/resource-observer/prepare-source.sh '../../incident-platforms/docker-compose/scripts/resource-observer'
build-resource-observer: prepare-resource-observer
	$(CARGO) build --locked --offline --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_BUILD)"
check-resource-observer: prepare-resource-observer
	$(CARGO) fmt --manifest-path "$(OBSERVER_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_BUILD)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_BUILD)" --all-targets -- -D warnings
	$(PYTHON) -m unittest discover -s tests -p test_observer_endpoint.py -v
up test full failover-app failover-collector failover-metadata query-failover: build-resource-observer
