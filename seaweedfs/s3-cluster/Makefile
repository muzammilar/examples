export PYTHONPATH := $(CURDIR)/scripts:$(CURDIR)/tests:$(CURDIR)/s3-workload
SHELL := /bin/sh
COMPOSE_PROJECT_NAME ?= seaweedfs-s3-cluster
SEAWEED_IMAGE ?= chrislusf/seaweedfs:4.55@sha256:7ca46aeae2f223b37e5d91593c17ab37738eec6df6ab69b48a0487f7643342b9
ETCD_IMAGE ?= gcr.io/etcd-development/etcd:v3.7.4@sha256:47d217be8ec4ca943954b5f4bf8029ee9bc0ffb05fbe2a44d579a1f640e03ed4
export SEAWEED_IMAGE ETCD_IMAGE
RESULTS_DIR ?= results/recovery
OBJECTS ?= 10000
LARGE_OBJECTS ?= 128
BENCH_SMALL_REQUESTS ?= 10000
BENCH_REQUESTS ?= 256
BENCH_LARGE_REQUESTS ?= 128
FAULT_DURATION ?= 600
export BENCH_SMALL_REQUESTS BENCH_REQUESTS BENCH_LARGE_REQUESTS FAULT_DURATION
export COMPOSE_PROJECT_NAME RESULTS_DIR OBJECTS LARGE_OBJECTS
COMPOSE := docker compose --project-name $(COMPOSE_PROJECT_NAME)
RUN := $(COMPOSE) run --rm --user $(shell id -u):$(shell id -g) tools
.NOTPARALLEL:
.PHONY: docker-up build up test benchmark failover disk-failure repair status cli down docker-down
docker-up:
	mkdir -p $(RESULTS_DIR)
	$(COMPOSE) up -d --wait --wait-timeout 300
build:
	python3 scripts/prepare_build.py
	$(COMPOSE) build tools
up: build-report-native build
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
	printf '%s\n' 'lock' 'volume.fix.replication -apply' 'unlock' | $(COMPOSE) exec -T master0 weed shell -master=master0:9333,master1:9333,master2:9333 -filer=filer0:8888
status:
	$(COMPOSE) ps
cli:
	$(COMPOSE) exec master0 weed shell -master=master0:9333,master1:9333,master2:9333 -filer=filer0:8888
down:
	$(RUN) drop
docker-down:
	python3 scripts/control.py docker-down

.PHONY: metadata-failure control-failure filer-failure gateway-failure role-failures
metadata-failure:
	FAULT_ROLE=etcd python3 scripts/control.py process
control-failure:
	FAULT_ROLE=master python3 scripts/control.py process
filer-failure:
	FAULT_TARGET=filer0 python3 scripts/control.py process
gateway-failure:
	FAULT_TARGET=s3api0 python3 scripts/control.py process
role-failures: metadata-failure control-failure filer-failure gateway-failure

.PHONY: replica-test
replica-test:
	$(COMPOSE) run --rm --user $(shell id -u):$(shell id -g) --entrypoint python tools /app/seaweed_bytes.py
	python3 scripts/metadata_audit.py

.PHONY: verify test-production unit-test
verify:
	python3 scripts/control.py verify
unit-test: build-report-native
	$(RUN) unit
	$(COMPOSE) run --rm --entrypoint python tools -m unittest -v test_traffic
	python3 -m unittest -v test_control test_metadata test_native test_teardown
	$(CARGO) test --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
test-production:
	$(MAKE) test
	$(MAKE) failover
	$(MAKE) disk-failure
	$(MAKE) role-failures
	$(MAKE) verify

.PHONY: cold-reopen
cold-reopen:
	python3 scripts/cold_reopen.py

.PHONY: report resource-report
report: build-report-native
	@"$(REPORT_TARGET)/debug/seaweedfs-saved-report" "$$RESULTS_DIR"
export REPORT_RESOURCE
resource-report: build-report-native
	@test -n "$${REPORT_RESOURCE:-}" || { echo 'Set REPORT_RESOURCE to a retained Docker resource journal' >&2; exit 1; }
	@"$(REPORT_TARGET)/debug/seaweedfs-saved-report" resources "$$REPORT_RESOURCE"

CARGO ?= cargo
override REPORT_MANIFEST := scripts/report-curator/Cargo.toml
override REPORT_TARGET := .build/report-curator
.PHONY: guard-report-build build-report-native check-report-native
verify failover disk-failure metadata-failure control-failure filer-failure gateway-failure cold-reopen multipart-failure replica-test: build-report-native
guard-report-build:
	@test ! -L .build && test ! -L "$(REPORT_TARGET)" || { echo 'Refuse linked report build paths' >&2; exit 1; }
	@test ! -L scripts && test ! -L scripts/report-curator && test ! -L scripts/report-curator/src || { echo 'Expected local report source ancestry' >&2; exit 1; }
	@test -L scripts/report-curator/src/resources && test "$$(readlink scripts/report-curator/src/resources)" = ../../../../../garage/s3-cluster/report-curator/src/resources || { echo 'Expected the tracked resource reducer link' >&2; exit 1; }
	@test "$$(cd scripts/report-curator/src/resources && pwd -P)" = "$$(cd ../.. && pwd -P)/garage/s3-cluster/report-curator/src/resources" || { echo 'Resource reducer source escaped its tracked path' >&2; exit 1; }
	@links=$$(find -H scripts/report-curator/src/resources -type l -print -quit) || exit 1; test -z "$$links" || { echo 'Refuse linked resource reducer files' >&2; exit 1; }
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
	python3 -m unittest -v test_control test_metadata
.PHONY: multipart-failure
multipart-failure:
	python3 scripts/multipart_control.py

# Optional resource observation uses this example's own binary and state.
override OBSERVER_ROOT := $(shell pwd -P)
override OBSERVER_SOURCE := scripts/resource-observer
override OBSERVER_TARGET := .build/resource-observer
OBSERVE_TARGET ?= verify
.PHONY: guard-resource-observer build-resource-observer check-resource-observer observe
guard-resource-observer:
	@test ! -L scripts && test "$$(readlink "$(OBSERVER_SOURCE)")" = '../../../observability/greptime-victoria/single-node/scripts/resource-observer' || { echo 'Expected the tracked SeaweedFS observer link' >&2; exit 1; }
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
	"$(OBSERVER_TARGET)/debug/comparison-resource-observer" --seaweedfs "$(OBSERVER_ROOT)" "$(COMPOSE_PROJECT_NAME)" "$(RESULTS_DIR)" -- "$(OBSERVE_TARGET)"
