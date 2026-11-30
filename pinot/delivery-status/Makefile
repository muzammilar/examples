SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3.13
CARGO ?= cargo
override REPORT_MANIFEST := scripts/delivery-report/Cargo.toml
override REPORT_BUILD := .build/delivery-report
export LAB_UID := $(shell id -u)
export COMPOSE_PROJECT_NAME := pinot-delivery-status
export EXPERIMENT_COTENANCY := Only this local Pinot delivery lab; prior labs stopped; shared Docker VM, not independent hosts.
export ROWS ?= 100000
export CONTROL_ROWS ?= 10000
.NOTPARALLEL:
.PHONY: check check-report guard-report-build docker-up up test failover down docker-down status preserve-stop test-production benchmark
check:
	$(PYTHON) scripts/lab.py check
guard-report-build:
	@test ! -L scripts && test -L scripts/resource-reducer && test "$$(readlink scripts/resource-reducer)" = ../../../observability/incident-platforms/docker-compose/scripts/resource-reducer || { echo 'Expected tracked resource reducer link' >&2; exit 1; }
	@test "$$(cd scripts/resource-reducer && pwd -P)" = "$$(cd ../.. && pwd -P)/observability/incident-platforms/docker-compose/scripts/resource-reducer" || { echo 'Resource reducer source escaped its tracked path' >&2; exit 1; }
	@links=$$(find -H scripts/resource-reducer -type l -print -quit) || exit 1; test -z "$$links" || { echo 'Resource reducer contains a linked file' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(REPORT_BUILD)" || { echo 'Report build paths must be real directories' >&2; exit 1; }
check-report: guard-report-build
	$(CARGO) test --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_BUILD)"
docker-up: check
	$(PYTHON) scripts/lab.py docker-up
up test failover benchmark: check
	$(PYTHON) scripts/observe.py $@-case PYTHON=$(PYTHON)
.PHONY: up-case test-case failover-case benchmark-case
up-case test-case failover-case benchmark-case:
	$(PYTHON) scripts/lab.py $(patsubst %-case,%,$@)
down docker-down status preserve-stop:
	$(PYTHON) scripts/lab.py $@
test-production:
	$(MAKE) test
	$(MAKE) failover
	$(MAKE) test

.PHONY: report
report: guard-report-build
	$(CARGO) run --locked --quiet --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_BUILD)"
