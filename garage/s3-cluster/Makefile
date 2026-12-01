export PYTHONPATH := $(CURDIR)/scripts:$(CURDIR)/tests:$(CURDIR)/s3-workload
SHELL := /bin/sh
.DEFAULT_GOAL := config
COMPOSE_PROJECT_NAME ?= garage-s3-cluster
GARAGE_IMAGE ?= dxflrs/garage:v2.6.0@sha256:4b5a318fc9fe2fbec5d3af590eeafe05d83492e6411266fa0b9e215c20264013
export GARAGE_IMAGE
RESULTS_DIR ?= results/recovery
OBJECTS ?= 10000
LARGE_OBJECTS ?= 128
S3_ACCESS_KEY ?= GK0123456789abcdef01234567
S3_SECRET_KEY ?= local-only-object-storage-secret-key
BENCH_SMALL_REQUESTS ?= 10000
BENCH_REQUESTS ?= 256
BENCH_LARGE_REQUESTS ?= 128
FAULT_DURATION ?= 900
export BENCH_SMALL_REQUESTS BENCH_REQUESTS BENCH_LARGE_REQUESTS FAULT_DURATION
export COMPOSE_PROJECT_NAME RESULTS_DIR OBJECTS LARGE_OBJECTS S3_ACCESS_KEY S3_SECRET_KEY
S3_DRIVER ?= python
ifneq ($(S3_DRIVER),python)
ifneq ($(S3_DRIVER),rust)
$(error S3_DRIVER must be python or rust)
endif
endif
export S3_DRIVER
override GARAGE_TOOLS_IMAGE_SUFFIX := tools
export GARAGE_TOOLS_IMAGE_SUFFIX
S3_WORKLOAD_SERVICE := tools
ifeq ($(S3_DRIVER),rust)
override GARAGE_TOOLS_IMAGE_SUFFIX := rust-audit
S3_WORKLOAD_SERVICE := rust-lifecycle-workload
RUST_DOCKER_HOST ?= unix:///var/run/docker.sock
export DOCKER_HOST := $(RUST_DOCKER_HOST)
export DOCKER_CONFIG := $(CURDIR)/.build/rust-docker-config
export COMPOSE_FILE := $(CURDIR)/docker-compose.yml:$(CURDIR)/docker-compose.rust.yml
export COMPOSE_DISABLE_ENV_FILE := 1
unexport DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH DOCKER_API_VERSION COMPOSE_ENV_FILES
unexport GARAGE_BOUND_RUST_IMAGE GARAGE_BOUND_TOOLS_IMAGE
ifneq ($(filter benchmark failover disk-failure gateway-failure multipart-failure test-production,$(MAKECMDGOALS)),)
$(error S3_DRIVER=rust fault/benchmark parity is unqualified)
endif
endif
COMPOSE := docker compose --project-name $(COMPOSE_PROJECT_NAME)
PYTHON_RUN := $(COMPOSE) run --rm --user $(shell id -u):$(shell id -g) tools
RUN := $(COMPOSE) run --rm --user $(shell id -u):$(shell id -g) $(S3_WORKLOAD_SERVICE)
SERVICES := garage0 garage1 garage2 garage3 garage4 garage5 garage6 garage7 garage8 s3
.NOTPARALLEL:
.PHONY: config docker-up build up test benchmark failover disk-failure repair status cli down docker-down
ifeq ($(S3_DRIVER),python)
.PHONY: python-project-check
python-project-check:
	python3 scripts/control.py python-project-check
config docker-up prepare-runtime test benchmark failover disk-failure cli down cold-reopen multipart-failure: python-project-check
endif
config:
	python3 scripts/config.py
ifeq ($(S3_DRIVER),rust)
docker-up: build-report-native rust-lifecycle-prepare
	python3 scripts/control.py rust-docker-up
else
docker-up: config
	$(COMPOSE) up -d --wait $(SERVICES)
endif
build: prepare-build-context
	$(COMPOSE) build tools
ifeq ($(S3_DRIVER),rust)
	$(COMPOSE) build rust-lifecycle-workload
endif
ifeq ($(S3_DRIVER),rust)
up: build-report-native rust-lifecycle-prepare
	python3 scripts/control.py rust-prepare-runtime "$(MAKE_COMMAND)"
else
up: build-report-native driver-check prepare-runtime
endif
	python3 scripts/control.py up

.PHONY: prepare-runtime
prepare-runtime: build-garage-bootstrap config build
	$(MAKE) garage-bootstrap
	$(MAKE) config
	python3 scripts/runtime_config.py
test: build-report-native driver-check
ifeq ($(S3_DRIVER),rust)
	python3 scripts/control.py rust-test
else
	$(PYTHON_RUN) unit
	$(RUN) test
endif
benchmark: driver-check
	python3 scripts/benchmark.py
failover: build-report-native
	python3 scripts/runtime_config.py
	python3 scripts/control.py process
disk-failure: build-report-native
	python3 scripts/runtime_config.py
	python3 scripts/control.py disk
repair: build-report-native
	python3 scripts/control.py repair
status:
	$(COMPOSE) ps
	$(COMPOSE) exec -T garage0 /garage status
cli:
	$(COMPOSE) run --rm --entrypoint /bin/sh tools
down: build-report-native driver-check
ifeq ($(S3_DRIVER),rust)
	python3 scripts/control.py prepare-rust-drop
endif
	$(RUN) drop
ifeq ($(S3_DRIVER),rust)
	python3 scripts/control.py record-rust-cleanup
endif
docker-down: build-report-native
	python3 scripts/control.py docker-down
ifneq ($(S3_DRIVER),rust)
	rm -rf config/generated
endif

.PHONY: verify test-production unit-test gateway-failure
verify: build-report-native
	python3 scripts/control.py verify
gateway-failure: build-report-native
	FAULT_TARGET=s3 python3 scripts/control.py process
unit-test: build-report-native guard-report-build
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)" resources::tests
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)" traffic::tests
	$(PYTHON_RUN) unit
	$(COMPOSE) run --rm --entrypoint python tools -m unittest -v test_placement test_reader test_multipart
	python3 -m unittest -v test_control test_teardown test_config test_multipart_history
test-production:
	$(MAKE) test
	$(MAKE) failover
	$(MAKE) disk-failure
	$(MAKE) gateway-failure
	$(MAKE) verify

.PHONY: cold-reopen
cold-reopen: build-report-native
	python3 scripts/cold_reopen.py

.PHONY: report resource-report
report: build-report-native
	@"$(REPORT_TARGET)/debug/garage-saved-report" "$$RESULTS_DIR"
export REPORT_RESOURCE
resource-report: build-report-native
	@test -n "$${REPORT_RESOURCE:-}" || { echo 'Set REPORT_RESOURCE to a retained Docker resource journal' >&2; exit 1; }
	@"$(REPORT_TARGET)/debug/garage-saved-report" resources "$$REPORT_RESOURCE"

.PHONY: recover-bootstrap
recover-bootstrap: build-report-native
	python3 scripts/control.py recover-bootstrap

.PHONY: multipart-failure
multipart-failure: build-report-native
	python3 scripts/multipart_control.py

.PHONY: rust-prepare rust-correctness
rust-prepare:
	sh scripts/prepare_rust_workload.sh
rust-correctness:
	sh scripts/rust_correctness.sh

.PHONY: rust-check-controls
rust-check-controls:
	python3 -m unittest -v test_rust_preflight test_rust_driver

.PHONY: driver-check rust-lifecycle-prepare
driver-check:
ifeq ($(S3_DRIVER),rust)
	@python3 -I -S -c 'import sys; sys.exit(sys.version_info < (3, 11))' || { echo 'Rust lifecycle requires Python 3.11+'; exit 1; }
endif
	python3 scripts/control.py driver-check

ifeq ($(S3_DRIVER),rust)
rust-lifecycle-prepare: driver-check
	sh scripts/prepare_rust_workload.sh
config build test down docker-down verify repair status cli recover-bootstrap cold-reopen: rust-lifecycle-prepare
endif

.PHONY: rust-finish-down
rust-finish-down: build-report-native
	@test "$(S3_DRIVER)" = rust || { echo 'Use S3_DRIVER=rust'; exit 1; }
	python3 scripts/control.py record-rust-cleanup
ifeq ($(S3_DRIVER),rust)
rust-finish-down: rust-lifecycle-prepare
endif

.PHONY: rust-disk-failure
rust-disk-failure: build-report-native
	@test "$(S3_DRIVER)" = rust || { echo 'Use S3_DRIVER=rust'; exit 1; }
	python3 scripts/control.py rust-disk
ifeq ($(S3_DRIVER),rust)
rust-disk-failure: rust-lifecycle-prepare
endif

# The example owns this small native build-context boundary; runtime control stays Python.
CARGO ?= cargo
override CONTEXT_TARGET := .build/context-builder
override CONTEXT_MANIFEST := build-context/Cargo.toml
.PHONY: guard-build-context build-context-tool prepare-build-context check-build-context
guard-build-context:
	@test ! -L .build && test ! -L "$(CONTEXT_TARGET)" || { echo 'Refuse linked context-builder paths'; exit 1; }
	@if test -d "$(CONTEXT_TARGET)"; then \
	  links=$$(find "$(CONTEXT_TARGET)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked context-builder contents'; exit 1; }; \
	fi
build-context-tool: guard-build-context
	$(CARGO) build --locked --offline --jobs 1 --manifest-path "$(CONTEXT_MANIFEST)" --target-dir "$(CONTEXT_TARGET)"
prepare-build-context: build-context-tool
	"$(CONTEXT_TARGET)/debug/garage-build-context"
check-build-context: guard-build-context
	$(CARGO) fmt --manifest-path "$(CONTEXT_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(CONTEXT_MANIFEST)" --target-dir "$(CONTEXT_TARGET)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(CONTEXT_MANIFEST)" --target-dir "$(CONTEXT_TARGET)" --all-targets -- -D warnings

# Offline saved report reduction; no lifecycle or data-plane calls.
override REPORT_MANIFEST := report-curator/Cargo.toml
override REPORT_TARGET := .build/report-curator
.PHONY: guard-report-build build-report-native check-report-native
guard-report-build:
	@links=$$(find report-curator -type l -print -quit) || exit 1; test -z "$$links" || { echo 'Refuse linked report source files' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(REPORT_TARGET)" || { echo 'Refuse linked report build paths' >&2; exit 1; }
	@test ! -L report-curator && test ! -L report-curator/src && test -d report-curator/src/resources && test ! -L report-curator/src/resources || { echo 'Expected the owned resource reducer directory' >&2; exit 1; }
	@links=$$(find report-curator/src/resources -type l -print -quit) || exit 1; test -z "$$links" || { echo 'Refuse linked resource reducer files' >&2; exit 1; }
	@if test -d "$(REPORT_TARGET)"; then \
	  links=$$(find "$(REPORT_TARGET)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked report build contents' >&2; exit 1; }; \
	fi
build-report-native: guard-report-build
	@$(CARGO) build --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
	@python3 scripts/recovery_evidence.py
check-report-native: guard-report-build
	$(CARGO) fmt --manifest-path "$(REPORT_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)" --all-targets -- -D warnings

# Pure host barriers must build before a live controller can mutate the lab.
.PHONY: placement-report check-recovery-evidence
placement-report: build-report-native
	@"$(REPORT_TARGET)/debug/garage-saved-report" placement "$$RESULTS_DIR"
check-recovery-evidence: build-report-native check-report-native
	python3 -m unittest -v test_control test_teardown test_recovery_evidence test_runtime_evidence test_rust_driver test_rust_preflight test_multipart_history

.PHONY: check-runtime-evidence
check-runtime-evidence: check-recovery-evidence

CARGO ?= cargo
override BOOTSTRAP_SOURCE := bootstrap-control
override BOOTSTRAP_REPO := ../..
include $(BOOTSTRAP_REPO)/garage/s3-cluster/bootstrap-control/build.mk
prepare-runtime: build-garage-bootstrap
override BOOTSTRAP_ENTRY := scripts/bootstrap.py

# The observer uses the tracked native collector, built into this example only.
override OBSERVER_ROOT := $(shell pwd -P)
override OBSERVER_SOURCE := scripts/resource-observer
override OBSERVER_TARGET := .build/resource-observer
OBSERVE_TARGET ?= verify
.PHONY: guard-resource-observer build-resource-observer check-resource-observer observe
guard-resource-observer:
	@test ! -L scripts && test "$$(readlink "$(OBSERVER_SOURCE)")" = '../../../observability/greptime-victoria/single-node/scripts/resource-observer' || { echo 'Expected the tracked Garage observer link' >&2; exit 1; }
	@source=$$(cd "$(OBSERVER_SOURCE)" && pwd -P) && test "$$source" = "$$(cd ../.. && pwd -P)/observability/greptime-victoria/single-node/scripts/resource-observer" || { echo 'Observer source escaped the checkout' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(OBSERVER_TARGET)" || { echo 'Refuse linked observer build ancestry' >&2; exit 1; }
	@for directory in "$(OBSERVER_SOURCE)/" "$(OBSERVER_TARGET)"; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo 'Refuse linked observer source/build contents' >&2; exit 1; }; \
	done
build-resource-observer: guard-resource-observer
	$(CARGO) build --locked --jobs 1 --manifest-path "$(OBSERVER_SOURCE)/Cargo.toml" --target-dir "$(OBSERVER_TARGET)"
check-resource-observer: build-resource-observer build-report-native
	$(CARGO) fmt --manifest-path "$(OBSERVER_SOURCE)/Cargo.toml" -- --check
	$(CARGO) clippy --locked --jobs 1 --all-targets --manifest-path "$(OBSERVER_SOURCE)/Cargo.toml" --target-dir "$(OBSERVER_TARGET)" -- -D warnings
	$(CARGO) test --locked --jobs 1 --manifest-path "$(OBSERVER_SOURCE)/Cargo.toml" --target-dir "$(OBSERVER_TARGET)"
	python3 -m unittest -v test_resource_observer
observe: build-resource-observer build-report-native
	"$(OBSERVER_TARGET)/debug/comparison-resource-observer" --garage "$(OBSERVER_ROOT)" "$(COMPOSE_PROJECT_NAME)" "$(RESULTS_DIR)" -- "$(OBSERVE_TARGET)"
