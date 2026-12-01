override PROJECT_DIR := $(shell pwd -P)
override PYTHONPATH := $(PROJECT_DIR)/scripts:$(PROJECT_DIR)/tests
export PYTHONPATH
SHELL := /bin/sh
COMPOSE_PROJECT_NAME ?= neon-branching
ROWS ?= 1000000
FAULT_SERVICE ?= sk0
RESULTS_DIR := $(PROJECT_DIR)/results
GARAGE_CONFIG_DIR := $(PROJECT_DIR)/config/generated
S3_ACCESS_KEY := GK0123456789abcdef01234567
S3_SECRET_KEY := local-only-object-storage-secret-key
export COMPOSE_PROJECT_NAME ROWS FAULT_SERVICE RESULTS_DIR GARAGE_CONFIG_DIR S3_ACCESS_KEY S3_SECRET_KEY
COMPOSE := docker compose
RUN := $(COMPOSE) run --rm runner
.NOTPARALLEL:
.PHONY: dependencies docker-up up test benchmark branch failover disk-failure chaos-compute compute-replacement test-production status cli down docker-down
dependencies: build-garage-bootstrap archive-lifecycle-rust
	$(MAKE) prepare-rust
	python3 scripts/garage_config.py
	mkdir -p results/generated
	$(COMPOSE) build runner
	$(COMPOSE) up -d --wait garage0 garage1 garage2 garage3 garage4 garage5 garage6 garage7 garage8 s3
	$(MAKE) garage-bootstrap
	$(COMPOSE) up -d --wait pg0 pg1 pg2
	$(COMPOSE) exec -T pg0 psql -U postgres -v ON_ERROR_STOP=1 -c "ALTER SYSTEM SET synchronous_standby_names = 'ANY 1 (pg1,pg2)'"
	$(COMPOSE) exec -T pg0 psql -U postgres -v ON_ERROR_STOP=1 -c 'SELECT pg_reload_conf()'
	$(RUN) wait-baseline
docker-up: dependencies
	$(COMPOSE) up -d --wait broker pageserver sk0 sk1 sk2
up:
	$(RUN) init
	$(COMPOSE) --profile workload up -d --wait compute
	@if test -f results/seed.json; then $(RUN) verify; else $(RUN) seed; fi
test:
	python3 -c 'from pathlib import Path; import time; r=Path("results"); [(p.rename(p.with_name(p.stem+"-before-"+str(time.time_ns())+".json"))) for n in ("correctness.json", "recovery-history.json") if (p:=r/n).exists()]'
	$(RUN) verify
	python3 -c 'import json; from pathlib import Path; r=Path("results"); assert json.load(open(r/"correctness.json")); assert not list(r.glob("fault-*.jsonl")) or json.load(open(r/"recovery-history.json")), "missing fresh recovery reconciliation"'
	python3 scripts/branch_readback.py
benchmark:
	python3 -c 'from pathlib import Path; import time; p=Path("results/query-benchmark.json"); p.exists() and p.rename(p.with_name("query-benchmark-before-"+str(time.time_ns())+".json"))'
	$(RUN) benchmark
	python3 -c 'import json; d=json.load(open("results/query-benchmark.json")); assert len(d)==4 and all(v["samples"]==20 and v["errors"]==0 for v in d.values()), "incomplete benchmark results"'
branch:
	$(RUN) branch
	$(COMPOSE) --profile workload up -d --wait branch
	$(RUN) verify-branch
failover:
	python3 scripts/fault.py process
disk-failure:
	python3 scripts/fault.py disk
chaos-compute:
	python3 scripts/fault.py compute
compute-replacement:
	python3 scripts/fault.py cache
test-production:
	$(MAKE) test
	$(MAKE) branch
	$(MAKE) failover
	$(MAKE) disk-failure
	$(MAKE) failover FAULT_SERVICE=sk1
	$(MAKE) chaos-compute
	$(MAKE) compute-replacement
	$(MAKE) test
status:
	$(COMPOSE) --profile workload ps
cli:
	$(COMPOSE) exec compute psql -p 55433 -U cloud_admin postgres
down:
	$(RUN) drop
docker-down:
	$(COMPOSE) --profile tools --profile workload down --volumes --remove-orphans
	@for image in '$(COMPOSE_PROJECT_NAME)-runner:dev' '$(COMPOSE_PROJECT_NAME)-tools:dev'; do if docker image inspect "$$image" >/dev/null 2>&1; then docker image rm "$$image"; fi; done
	rm -rf config/generated

# Local build context is generated from the tracked source link.
clean-build:
	rm -rf .build

CARGO ?= cargo
override OBSERVATION_SOURCE := scripts/observation-report
override OBSERVATION_BUILD := .build/observation-report
override OBSERVATION_LINK := ../../../../greptimedb/docker-compose-cluster/scripts/observation-report
override OBSERVATION_BRIDGE := ../../kubernetes-statefulset/scripts/production_observations.py

.PHONY: guard-fault-controller guard-observation-build build-observation-report check-observation-report
failover disk-failure chaos-compute compute-replacement: guard-archive-state build-observation-report build-storage-evidence
guard-fault-controller:
	@test ! -L scripts && test -f scripts/fault.py && test ! -L scripts/fault.py || { echo 'Expected the local fault controller' >&2; exit 1; }
guard-observation-build: guard-fault-controller
	@test "$$(readlink "$(OBSERVATION_SOURCE)")" = "$(OBSERVATION_LINK)" && test "$$(readlink scripts/production_observations.py)" = "$(OBSERVATION_BRIDGE)" || { echo 'Expected the tracked observation reporter source links' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(OBSERVATION_BUILD)" || { echo 'Observation reporter build paths must be real directories' >&2; exit 1; }
	@source=$$(cd "$(OBSERVATION_SOURCE)" && pwd -P) && test "$$source" = "$$(cd ../../.. && pwd -P)/greptimedb/docker-compose-cluster/scripts/observation-report" || { echo 'Observation source escaped the checkout' >&2; exit 1; }
	@for directory in "$(OBSERVATION_SOURCE)/" "$(OBSERVATION_BUILD)"; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo "Refuse linked reporter contents in $$directory" >&2; exit 1; }; \
	done
build-observation-report: guard-observation-build
	$(CARGO) build --locked --jobs 1 --manifest-path "$(OBSERVATION_SOURCE)/Cargo.toml" --target-dir "$(OBSERVATION_BUILD)"
check-observation-report: build-observation-report
	$(CARGO) fmt --manifest-path "$(OBSERVATION_SOURCE)/Cargo.toml" -- --check
	$(CARGO) clippy --locked --jobs 1 --all-targets --manifest-path "$(OBSERVATION_SOURCE)/Cargo.toml" --target-dir "$(OBSERVATION_BUILD)" -- -D warnings
	$(CARGO) test --locked --jobs 1 --manifest-path "$(OBSERVATION_SOURCE)/Cargo.toml" --target-dir "$(OBSERVATION_BUILD)"
	python3 -m unittest discover -s tests -p 'test_production_observations.py'

override STORAGE_SOURCE := scripts/storage-evidence
override STORAGE_BUILD := .build/storage-evidence
override STORAGE_LINK := ../../kubernetes-statefulset/scripts/storage-evidence
override STORAGE_BRIDGE := ../../kubernetes-statefulset/scripts/storage_evidence.py

.PHONY: guard-storage-evidence build-storage-evidence check-storage-evidence
guard-storage-evidence: guard-fault-controller
	@test "$$(readlink "$(STORAGE_SOURCE)")" = "$(STORAGE_LINK)" && test "$$(readlink scripts/storage_evidence.py)" = "$(STORAGE_BRIDGE)" || { echo 'Expected the tracked storage checker links' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(STORAGE_BUILD)" || { echo 'Storage checker build paths must be real directories' >&2; exit 1; }
	@source=$$(cd "$(STORAGE_SOURCE)" && pwd -P) && test "$$source" = "$$(cd .. && pwd -P)/kubernetes-statefulset/scripts/storage-evidence" || { echo 'Storage checker source escaped the checkout' >&2; exit 1; }
	@for directory in "$(STORAGE_SOURCE)/" "$(STORAGE_BUILD)"; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo "Refuse linked storage checker contents in $$directory" >&2; exit 1; }; \
	done
build-storage-evidence: guard-storage-evidence
	$(CARGO) build --locked --jobs 1 --manifest-path "$(STORAGE_SOURCE)/Cargo.toml" --target-dir "$(STORAGE_BUILD)"
check-storage-evidence: build-storage-evidence build-observation-report
	$(CARGO) fmt --manifest-path "$(STORAGE_SOURCE)/Cargo.toml" -- --check
	$(CARGO) clippy --locked --jobs 1 --all-targets --manifest-path "$(STORAGE_SOURCE)/Cargo.toml" --target-dir "$(STORAGE_BUILD)" -- -D warnings
	$(CARGO) test --locked --jobs 1 --manifest-path "$(STORAGE_SOURCE)/Cargo.toml" --target-dir "$(STORAGE_BUILD)"
	python3 -m unittest discover -s tests -p 'test_storage_evidence.py'

override ARCHIVE_PROJECT = $(COMPOSE_PROJECT_NAME)
override ARCHIVE_KIND :=

up test benchmark down docker-down cli clean-build branch failover disk-failure chaos-compute compute-replacement test-production: guard-archive-state

include ../prepare-workload.mk

CARGO ?= cargo
override BOOTSTRAP_SOURCE := garage-bootstrap
override BOOTSTRAP_REPO := ../../..
include $(BOOTSTRAP_REPO)/garage/s3-cluster/bootstrap-control/build.mk
dependencies: build-garage-bootstrap
override BOOTSTRAP_ENTRY := scripts/garage_bootstrap.py
