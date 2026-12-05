override PROJECT_DIR := $(shell pwd -P)
override PYTHONPATH := $(PROJECT_DIR)/scripts:$(PROJECT_DIR)/tests
export PYTHONPATH
SHELL := /bin/sh
override COMPOSE_PROJECT_NAME := qdrant-turboquant
POINTS ?= 100000
DIMENSIONS ?= 384
QUERIES ?= 100
HNSW_EF ?= 128
CONCURRENCY ?= 4
DURATION ?= 10
FAULT_SERVICE ?=
export COMPOSE_PROJECT_NAME POINTS DIMENSIONS QUERIES HNSW_EF CONCURRENCY DURATION FAULT_SERVICE
override COMPOSE := docker compose --env-file /dev/null --project-name qdrant-turboquant --project-directory "$(PROJECT_DIR)" --file "$(PROJECT_DIR)/docker-compose.yml"
override RUN := $(COMPOSE) run --rm vector-workload
.NOTPARALLEL:
.PHONY: docker-up up test benchmark failover write-leader-failure disk-failure recover test-production status down docker-down
docker-up: guard-native-session archive-completed-lifecycle
	mkdir -p results
	$(COMPOSE) build q0 vector-workload
	$(COMPOSE) up -d --wait --wait-timeout 300 q0 q1 q2
	$(RUN) ready
up:
	$(RUN) setup
	@if test -f results/seed.json; then $(RUN) verify; else $(RUN) seed; fi
test:
	@test ! -L results/physical-placement.json && test ! -L results/recovery-history.json || { echo 'Refuse linked verifier output before running the workload' >&2; exit 1; }
	python3 -c 'from pathlib import Path; import time; r=Path("results"); [(p.rename(p.with_name(p.stem+"-before-"+str(time.time_ns())+".json"))) for n in ("physical-placement.json", "recovery-history.json") if (p:=r/n).exists()]'
	$(RUN) ready
	$(RUN) verify
	python3 -c 'import json; from pathlib import Path; r=Path("results"); h=json.load(open(r/"recovery-history.json")); assert h["full_baseline"] and h["missing_acknowledged"]==0 and h["wrong_values_or_routing"]==0 and len(json.load(open(r/"physical-placement.json")))==36, "incomplete physical-copy verification"'
benchmark:
	python3 scripts/run_benchmark.py
write-leader-failure:
	$(CONTROLLER_PROGRAM) write-leader "$(PROJECT_DIR)"
failover:
	$(CONTROLLER_PROGRAM) process "$(PROJECT_DIR)"
disk-failure:
	$(CONTROLLER_PROGRAM) disk "$(PROJECT_DIR)"
recover:
	$(CONTROLLER_PROGRAM) recover "$(PROJECT_DIR)"
test-production:
	$(MAKE) test
	$(MAKE) failover
	$(MAKE) write-leader-failure
	$(MAKE) disk-failure
	$(MAKE) failover FAULT_SERVICE=q1
	$(MAKE) test
status:
	$(COMPOSE) ps
	$(RUN) api q0 GET /cluster null
down:
	$(RUN) drop
docker-down:
	$(COMPOSE) --profile tools down --volumes --remove-orphans
	docker image rm $(COMPOSE_PROJECT_NAME)-workload:dev $(COMPOSE_PROJECT_NAME)-server:dev

CARGO ?= cargo
override OBSERVATION_SOURCE := scripts/observation-report
override OBSERVATION_BUILD := .build/observation-report
override OBSERVATION_LINK := ../../../greptimedb/docker-compose-cluster/scripts/observation-report

.PHONY: guard-controller-scripts guard-observation-build build-observation-report check-observation-report
failover write-leader-failure disk-failure: guard-archive-state build-observation-report
recover: guard-archive-state guard-controller-scripts
guard-controller-scripts:
	@test -d scripts && test ! -L scripts || { echo 'Controller sources must use the checkout directory' >&2; exit 1; }
guard-observation-build: guard-controller-scripts
	@test "$$(readlink "$(OBSERVATION_SOURCE)")" = "$(OBSERVATION_LINK)" || { echo 'Expected the tracked observation reporter source link' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(OBSERVATION_BUILD)" || { echo 'Observation reporter build paths must be real directories' >&2; exit 1; }
	@source=$$(cd "$(OBSERVATION_SOURCE)" && pwd -P) && test "$$source" = "$$(cd ../.. && pwd -P)/greptimedb/docker-compose-cluster/scripts/observation-report" || { echo 'Observation source escaped the checkout' >&2; exit 1; }
	@for directory in "$(OBSERVATION_SOURCE)/" "$(OBSERVATION_BUILD)"; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo "Refuse linked reporter contents in $$directory" >&2; exit 1; }; \
	done
build-observation-report: guard-observation-build
	$(CARGO) build --locked --jobs 1 --manifest-path "$(OBSERVATION_SOURCE)/Cargo.toml" --target-dir "$(OBSERVATION_BUILD)"
check-observation-report: build-observation-report
	$(CARGO) fmt --manifest-path "$(OBSERVATION_SOURCE)/Cargo.toml" -- --check
	$(CARGO) clippy --locked --jobs 1 --all-targets --manifest-path "$(OBSERVATION_SOURCE)/Cargo.toml" --target-dir "$(OBSERVATION_BUILD)" -- -D warnings
	$(CARGO) test --locked --jobs 1 --manifest-path "$(OBSERVATION_SOURCE)/Cargo.toml" --target-dir "$(OBSERVATION_BUILD)"

archive-completed-lifecycle: guard-native-session
include ../../tools/compose-archive.mk

.PHONY: guard-native-session guard-native-fences
up test benchmark failover write-leader-failure disk-failure down docker-down: guard-native-session
recover: guard-native-fences
guard-native-fences:
	@test ! -L results || { echo 'Native controller requires an unlinked results directory' >&2; exit 1; }
	@for marker in controller-fence-unresolved.json controller-remote-unresolved.json; do \
	  test ! -e "results/$$marker" && test ! -L "results/$$marker" || { echo 'Native controller has unresolved state; preserve evidence and diagnose it before continuing' >&2; exit 1; }; \
	done
guard-native-session: guard-native-fences
	@for marker in controller-active.json pending-replacement.json; do \
	  test ! -e "results/$$marker" && test ! -L "results/$$marker" || { echo 'Native controller has unresolved state; use make recover for a proved native disk replacement or diagnose legacy state before lifecycle changes' >&2; exit 1; }; \
	done

.PHONY: guard-shard-recovery build-shard-recovery check-shard-recovery
failover write-leader-failure disk-failure recover: build-deployment-controller
guard-shard-recovery: guard-controller-scripts
	@python3 -c 'from pathlib import Path; paths=(Path.cwd(), Path("scripts/recovery_evidence.py").absolute()); assert all(not p.is_symlink() for path in paths for p in (path,*path.parents)), "Linked recovery source ancestry"'
	@test -d shard-recovery && test ! -L shard-recovery && test ! -L scripts/recovery_evidence.py || { echo 'Expected local recovery policy sources' >&2; exit 1; }
	@test ! -L .build && test ! -L .build/shard-recovery || { echo 'Refuse linked recovery build paths' >&2; exit 1; }
	@for tree in shard-recovery .build/shard-recovery; do \
	  test ! -d "$$tree" || { links=$$(find "$$tree" -type l -print -quit) && test -z "$$links"; } || { echo "Refuse linked recovery contents: $$tree" >&2; exit 1; }; \
	done
build-shard-recovery: guard-shard-recovery
	$(CARGO) build --locked --jobs 1 --manifest-path shard-recovery/Cargo.toml --target-dir .build/shard-recovery
check-shard-recovery: build-shard-recovery
	$(CARGO) fmt --manifest-path shard-recovery/Cargo.toml -- --check
	$(CARGO) clippy --locked --jobs 1 --all-targets --manifest-path shard-recovery/Cargo.toml --target-dir .build/shard-recovery -- -D warnings
	$(CARGO) test --locked --jobs 1 --manifest-path shard-recovery/Cargo.toml --target-dir .build/shard-recovery
	python3 -m unittest discover -s tests -p 'test_recovery_evidence.py'

# Native fault/recovery orchestration, with independent Go data verification.
override DEPLOYMENT_SOURCE := deployment-controller
override DEPLOYMENT_TARGET := .build/deployment-controller
override CONTROLLER_PROGRAM := $(DEPLOYMENT_TARGET)/debug/qdrant-deployment-controller
.PHONY: guard-deployment-controller build-deployment-controller check-deployment-controller
guard-deployment-controller:
	@test -d "$(DEPLOYMENT_SOURCE)" && test ! -L "$(DEPLOYMENT_SOURCE)" && test ! -L .build && test ! -L "$(DEPLOYMENT_TARGET)" || { echo 'Expected local native controller/build directories' >&2; exit 1; }
	@for module in process state; do \
	  test "$$(readlink "$(DEPLOYMENT_SOURCE)/source-links/$$module.rs")" = "../../../../greptimedb/docker-compose-cluster/deployment-controller/src/$$module.rs" || { echo 'Unexpected native supervision source link' >&2; exit 1; }; \
	done
	@for tree in "$(DEPLOYMENT_SOURCE)/src" "$(DEPLOYMENT_TARGET)"; do \
	  test ! -d "$$tree" || { links=$$(find "$$tree" -type l -print -quit) && test -z "$$links"; } || { echo 'Refuse linked native source/build contents' >&2; exit 1; }; \
	done
build-deployment-controller: guard-deployment-controller build-shard-recovery
	$(CARGO) build --locked --jobs 1 --manifest-path "$(DEPLOYMENT_SOURCE)/Cargo.toml" --target-dir "$(DEPLOYMENT_TARGET)"
check-deployment-controller: build-deployment-controller build-observation-report
	$(CARGO) fmt --manifest-path "$(DEPLOYMENT_SOURCE)/Cargo.toml" -- --check
	$(CARGO) test --locked --jobs 1 --manifest-path "$(DEPLOYMENT_SOURCE)/Cargo.toml" --target-dir "$(DEPLOYMENT_TARGET)"
	$(CARGO) clippy --locked --jobs 1 --all-targets --manifest-path "$(DEPLOYMENT_SOURCE)/Cargo.toml" --target-dir "$(DEPLOYMENT_TARGET)" -- -D warnings
