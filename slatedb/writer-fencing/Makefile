SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3.13
export LAB_UID := $(shell id -u)
export COMPOSE_PROJECT_NAME := slatedb-writer-fencing
export EXPERIMENT_COTENANCY := Only this local SlateDB/SeaweedFS lab; previous lab clusters stopped; one Docker VM, not independent hosts.
export ROWS ?= 100000
export CONTROL_ROWS ?= 10000
export PAYLOAD_BYTES ?= 1024
export BATCH_SIZE ?= 128
.NOTPARALLEL:
.PHONY: check docker-up up test failover down docker-down preserve-stop status test-production
check:
	./scripts/lab.sh check
docker-up: check
	./scripts/lab.sh docker-up
up test failover: check
	"$(OBSERVER_BUILD)/debug/incident-resource-observer" $@-case PYTHON=$(PYTHON)
.PHONY: up-case test-case failover-case
up-case test-case failover-case:
	./scripts/lab.sh $(patsubst %-case,%,$@)
down docker-down preserve-stop status:
	./scripts/lab.sh $@
test-production:
	$(MAKE) test
	$(MAKE) failover
	$(MAKE) test

CARGO ?= cargo
override REPORT_TARGET := .build/report-curator
REPORT_MANIFEST := report-curator/Cargo.toml
.PHONY: guard-report-build build-report check-report report
guard-report-build:
	@test ! -L scripts && test -L scripts/resource-reducer && test "$$(readlink scripts/resource-reducer)" = ../../../observability/incident-platforms/docker-compose/scripts/resource-reducer || { echo 'Expected tracked resource reducer link' >&2; exit 1; }
	@test "$$(cd scripts/resource-reducer && pwd -P)" = "$$(cd ../.. && pwd -P)/observability/incident-platforms/docker-compose/scripts/resource-reducer" || { echo 'Resource reducer source escaped its tracked path' >&2; exit 1; }
	@links=$$(find -H scripts/resource-reducer -type l -print -quit) || exit 1; test -z "$$links" || { echo 'Resource reducer contains a linked file' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(REPORT_TARGET)" || { echo 'Report build paths must be real directories'; exit 1; }
	@if [ -d "$(REPORT_TARGET)" ]; then \
	  links=$$(find "$(REPORT_TARGET)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Report build contains a linked path'; exit 1; }; \
	fi
build-report: guard-report-build
	@$(CARGO) build --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
check-report: guard-report-build
	$(CARGO) fmt --manifest-path "$(REPORT_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)" --all-targets -- -D warnings
report: build-report
	@"$(REPORT_TARGET)/debug/slatedb-fencing-report"

# Materialize the tracked stateless observer source; own Cargo build and results.
override OBSERVER_MANIFEST := .build/resource-observer-source/Cargo.toml
override OBSERVER_BUILD := .build/resource-observer
.PHONY: prepare-resource-observer build-resource-observer check-resource-observer
prepare-resource-observer:
	sh scripts/resource-observer/prepare-source.sh '../../../observability/incident-platforms/docker-compose/scripts/resource-observer'
build-resource-observer: prepare-resource-observer
	$(CARGO) build --locked --offline --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_BUILD)"
check-resource-observer: prepare-resource-observer
	$(CARGO) fmt --manifest-path "$(OBSERVER_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_BUILD)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_BUILD)" --all-targets -- -D warnings
	$(PYTHON) -m unittest discover -s tests -p test_observer_endpoint.py -v
up test failover: build-resource-observer
