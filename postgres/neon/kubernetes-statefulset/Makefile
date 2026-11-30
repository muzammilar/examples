override PROJECT_DIR := $(shell pwd -P)
override PYTHONPATH := $(PROJECT_DIR)/scripts:$(PROJECT_DIR)/tests
export PYTHONPATH
SHELL := /bin/sh
override CLUSTER_NAME := neon-storage
override KUBECONFIG := $(PROJECT_DIR)/results/kubeconfig
export KUBECONFIG
override KUBECTL := kubectl --context kind-$(CLUSTER_NAME) -n neon-lab
ROWS ?= 1000000
export ROWS
override SUPPORT := $(MAKE) -C dependencies COMPOSE_PROJECT_NAME=neon-kind-support GARAGE_CONFIG_DIR=$(PROJECT_DIR)/config/generated RESULTS_DIR=$(PROJECT_DIR)/results/support
override RUN := $(KUBECTL) exec client -- sh /app/entrypoint.sh
.NOTPARALLEL:
.PHONY: kind-up up test benchmark branch status down kind-down failover disk-failure chaos-compute compute-replacement chaos-node test-production
kind-up: archive-lifecycle-rust
	$(MAKE) prepare-rust
	python3 scripts/config.py
	$(SUPPORT) dependencies
	docker build -f Dockerfile.safekeeper -t neon-kind-safekeeper:dev .
	python3 scripts/import_images.py
	@kind get clusters | rg -qx '$(CLUSTER_NAME)' || kind create cluster --name $(CLUSTER_NAME) --image kindest/node:v1.34.0 --config kind-config.json
	@for node in $$(kind get nodes --name $(CLUSTER_NAME)); do docker network connect --gw-priority -1 neon-kind-support_default $$node || docker network inspect neon-kind-support_default --format '{{range .Containers}}{{println .Name}}{{end}}' | rg -qx "$$node"; done
	python3 scripts/pin_node_ips.py
	python3 scripts/load_images.py
up:
	python3 scripts/config.py objects
	$(KUBECTL) apply -f storage.json
	$(KUBECTL) rollout status statefulset/broker --timeout=180s
	$(KUBECTL) rollout status statefulset/pageserver --timeout=300s
	@for name in sk0 sk1 sk2; do $(KUBECTL) rollout status statefulset/$$name --timeout=180s || exit 1; done
	$(KUBECTL) wait --for=condition=Ready pod/client --timeout=180s
	$(RUN) init
	$(KUBECTL) apply -f compute.json
	$(KUBECTL) rollout status statefulset/compute --timeout=300s
	python3 scripts/wait_sql.py NEON_DSN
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
	$(KUBECTL) apply -f branch.json
	$(KUBECTL) rollout status statefulset/branch --timeout=300s
	python3 scripts/wait_sql.py BRANCH_DSN
	$(RUN) verify-branch
failover:
	python3 scripts/fault.py wal-process
disk-failure:
	python3 scripts/fault.py wal-disk
chaos-compute:
	python3 scripts/fault.py compute-process
compute-replacement:
	python3 scripts/fault.py compute-cache
chaos-node:
	python3 scripts/fault.py node
test-production:
	$(MAKE) test
	$(MAKE) branch
	$(MAKE) failover
	$(MAKE) disk-failure
	$(MAKE) chaos-node
	$(MAKE) chaos-compute
	$(MAKE) compute-replacement
	$(MAKE) test
status:
	$(KUBECTL) get pods,pvc,statefulsets
down:
	$(RUN) drop
	$(KUBECTL) delete namespace neon-lab --wait=true
kind-down:
	kind delete cluster --name $(CLUSTER_NAME)
	$(SUPPORT) docker-down
	docker image rm neon-kind-safekeeper:dev
	python3 scripts/import_images.py clean
	rm -f kind-config.json images.json storage.json compute.json branch.json results/kubeconfig
	rm -rf config/generated .build

# Local build context is generated from the tracked source link.
clean-build:
	rm -rf .build

# Separate dependency/storage cases; the core five-case rerun stays independent.
.PHONY: pageserver-outage pageserver-cache chaos-s3 chaos-wal-quorum test-dependencies
pageserver-outage pageserver-cache:
	python3 scripts/dependency_fault.py $@
chaos-s3:
	python3 scripts/dependency_fault.py s3
chaos-wal-quorum:
	python3 scripts/dependency_fault.py wal-quorum
test-dependencies:
	$(MAKE) pageserver-outage
	$(MAKE) pageserver-cache
	$(MAKE) chaos-wal-quorum
	$(MAKE) chaos-s3
	$(MAKE) test

.PHONY: backup-restore
backup-restore:
	python3 scripts/dependency_fault.py backup

.PHONY: test-fencing
test-fencing:
	python3 -m unittest discover -s tests -p 'test_fencing.py'

# The two labs emit the same writer/reader journal schema. Build the tracked
# source locally, using Neon-owned build state.
CARGO ?= cargo
override OBSERVATION_SOURCE := scripts/observation-report
override OBSERVATION_BUILD := .build/observation-report
override OBSERVATION_LINK := ../../../../greptimedb/docker-compose-cluster/scripts/observation-report

.PHONY: guard-observation-build build-observation-report check-observation-report
failover disk-failure chaos-compute compute-replacement chaos-node pageserver-outage pageserver-cache chaos-s3 chaos-wal-quorum backup-restore: guard-archive-state build-observation-report build-storage-evidence
guard-observation-build:
	@test -L "$(OBSERVATION_SOURCE)" && test "$$(readlink "$(OBSERVATION_SOURCE)")" = "$(OBSERVATION_LINK)" || { echo 'Expected the tracked observation reporter source link' >&2; exit 1; }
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
.PHONY: guard-storage-build build-storage-evidence check-storage-evidence
guard-storage-build:
	@test ! -L scripts && test ! -L .build || { echo 'Expected owned native storage build paths' >&2; exit 1; }
	@for directory in "$(STORAGE_SOURCE)" "$(STORAGE_BUILD)"; do \
	  test ! -L "$$directory" && { test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; }; } || { echo "Refuse linked storage checker contents in $$directory" >&2; exit 1; }; \
	done
build-storage-evidence: guard-storage-build
	$(CARGO) build --locked --jobs 1 --manifest-path "$(STORAGE_SOURCE)/Cargo.toml" --target-dir "$(STORAGE_BUILD)"
check-storage-evidence: build-storage-evidence
	$(CARGO) fmt --manifest-path "$(STORAGE_SOURCE)/Cargo.toml" -- --check
	$(CARGO) clippy --locked --jobs 1 --all-targets --manifest-path "$(STORAGE_SOURCE)/Cargo.toml" --target-dir "$(STORAGE_BUILD)" -- -D warnings
	$(CARGO) test --locked --jobs 1 --manifest-path "$(STORAGE_SOURCE)/Cargo.toml" --target-dir "$(STORAGE_BUILD)"
	python3 -m unittest discover -s tests -p 'test_storage_evidence.py'

override ARCHIVE_PROJECT := neon-kind-support
override ARCHIVE_KIND := --kind neon-storage

up test benchmark branch failover disk-failure chaos-compute compute-replacement chaos-node test-production down kind-down pageserver-outage pageserver-cache chaos-s3 chaos-wal-quorum test-dependencies backup-restore cli clean-build: guard-archive-state

include ../prepare-workload.mk
