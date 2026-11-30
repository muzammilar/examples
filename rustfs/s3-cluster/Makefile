export PYTHONPATH := $(CURDIR)/scripts:$(CURDIR)/tests:$(CURDIR)/s3-workload
SHELL := /bin/sh
COMPOSE_PROJECT_NAME ?= rustfs-s3-cluster
RESULTS_DIR ?= results/recovery
OBJECTS ?= 10000
LARGE_OBJECTS ?= 128
BENCH_SMALL_REQUESTS ?= 10000
BENCH_REQUESTS ?= 256
BENCH_LARGE_REQUESTS ?= 128
FAULT_DURATION ?= 900
export BENCH_SMALL_REQUESTS BENCH_REQUESTS BENCH_LARGE_REQUESTS FAULT_DURATION
export COMPOSE_PROJECT_NAME RESULTS_DIR OBJECTS LARGE_OBJECTS
unexport RUSTFS_AUDIT_IMAGE
COMPOSE := docker compose --project-name $(COMPOSE_PROJECT_NAME)
RUN := $(COMPOSE) run --rm --user $(shell id -u):$(shell id -g) tools
.NOTPARALLEL:
.PHONY: docker-up build up test benchmark failover disk-failure repair status cli down docker-down
docker-up: build
	mkdir -p $(RESULTS_DIR)
	$(COMPOSE) up --no-deps --abort-on-container-exit --exit-code-from init init
	$(COMPOSE) up -d --wait --wait-timeout 600
build:
	python3 scripts/prepare_build.py
	$(COMPOSE) build tools
up: build-physical-audit build
	python3 scripts/control.py up
test:
	$(RUN) unit
	$(RUN) test
benchmark:
	python3 scripts/benchmark.py
failover:
	python3 scripts/control.py process
disk-failure:
	python3 scripts/control.py disk
repair:
	python3 scripts/control.py repair
status:
	$(COMPOSE) ps
cli:
	$(COMPOSE) run --rm --entrypoint /bin/sh tools
down:
	$(RUN) drop
docker-down:
	python3 scripts/control.py docker-down

.PHONY: verify unit-test gateway-failure test-production recover-bootstrap cold-reopen
verify:
	python3 scripts/control.py verify
unit-test: build-report-native build-physical-audit
	$(RUN) unit
	$(COMPOSE) run --rm --entrypoint python tools -m unittest -v test_traffic test_reader test_native test_physical
	python3 -m unittest -v test_control test_teardown test_traffic_evidence
	$(CARGO) test --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
gateway-failure:
	FAULT_TARGET=s3 python3 scripts/control.py process
test-production:
	$(MAKE) test
	$(MAKE) failover FAULT_TARGET=rustfs0
	$(MAKE) failover FAULT_TARGET=rustfs3
	$(MAKE) disk-failure FAULT_TARGET=rustfs0
	$(MAKE) gateway-failure
	$(MAKE) verify
recover-bootstrap:
	python3 scripts/control.py recover-bootstrap
cold-reopen:
	python3 scripts/cold_reopen.py

.PHONY: report
report: build-report-native
	@"$(REPORT_TARGET)/debug/rustfs-saved-report" "$$RESULTS_DIR"

CARGO ?= cargo
override REPORT_MANIFEST := scripts/report-curator/Cargo.toml
override REPORT_TARGET := .build/report-curator
.PHONY: guard-report-build build-report-native check-report-native
guard-report-build: guard-physical-source
	@test ! -L scripts && test ! -L scripts/report-curator || { echo 'Refuse linked report source paths' >&2; exit 1; }
	@links=$$(find scripts/report-curator -type l -print -quit) && test -z "$$links" || { echo 'Refuse linked report source input' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(REPORT_TARGET)" || { echo 'Refuse linked report build paths' >&2; exit 1; }
	@if test -d "$(REPORT_TARGET)"; then \
	  links=$$(find "$(REPORT_TARGET)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked report build contents' >&2; exit 1; }; \
	fi
build-report-native: guard-report-build
	@$(CARGO) build --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
check-report-native: build-report-native
	$(CARGO) fmt --manifest-path "$(REPORT_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)" --all-targets -- -D warnings
	python3 -m unittest -v test_traffic_evidence
up repair verify failover disk-failure gateway-failure recover-bootstrap recover-replacement cold-reopen: build-report-native
RECOVERY_CASE ?=
export RECOVERY_CASE
.PHONY: recover-replacement
recover-replacement:
	python3 scripts/control.py recover-replacement

# Native filesystem and API receipt checks; SDK/network remain in Python.
override PHYSICAL_MANIFEST := physical-audit/Cargo.toml
override PHYSICAL_TARGET := .build/physical-audit
.PHONY: guard-physical-source guard-physical-build build-physical-audit check-physical-audit
repair verify failover disk-failure gateway-failure recover-bootstrap recover-replacement cold-reopen: build-physical-audit
guard-physical-source:
	@test ! -L physical-audit || { echo 'Refuse linked physical-audit source'; exit 1; }
	@links=$$(find physical-audit -type l -print -quit) && test -z "$$links" || { echo 'Refuse linked physical-audit input'; exit 1; }
guard-physical-build: guard-physical-source
	@test ! -L .build && test ! -L "$(PHYSICAL_TARGET)" || { echo 'Refuse linked physical-audit build ancestry' >&2; exit 1; }
	@if test -d "$(PHYSICAL_TARGET)"; then \
	  links=$$(find "$(PHYSICAL_TARGET)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked physical-audit build contents' >&2; exit 1; }; \
	fi
build-physical-audit: guard-physical-build
	$(CARGO) build --locked --jobs 1 --manifest-path "$(PHYSICAL_MANIFEST)" --target-dir "$(PHYSICAL_TARGET)"
check-physical-audit: build-physical-audit
	$(CARGO) fmt --manifest-path "$(PHYSICAL_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(PHYSICAL_MANIFEST)" --target-dir "$(PHYSICAL_TARGET)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(PHYSICAL_MANIFEST)" --target-dir "$(PHYSICAL_TARGET)" --all-targets -- -D warnings
	python3 -m unittest -v test_native test_control test_teardown
