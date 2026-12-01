export PYTHONPATH := $(CURDIR)/scripts:$(CURDIR)/tests
SHELL := /bin/sh
COMPOSE_PROJECT_NAME := qdrant-turboquant
POINTS ?= 100000
DIMENSIONS ?= 384
QUERIES ?= 100
HNSW_EF ?= 128
CONCURRENCY ?= 4
DURATION ?= 10
FAULT_SERVICE ?=
export COMPOSE_PROJECT_NAME POINTS DIMENSIONS QUERIES HNSW_EF CONCURRENCY DURATION FAULT_SERVICE
COMPOSE := docker compose
RUN := $(COMPOSE) run --rm vector-workload
.NOTPARALLEL:
.PHONY: docker-up up test benchmark failover write-leader-failure disk-failure recover test-production status down docker-down
docker-up: archive-completed-lifecycle
	mkdir -p results
	$(COMPOSE) build q0 vector-workload
	$(COMPOSE) up -d --wait --wait-timeout 300 q0 q1 q2
	$(RUN) ready
up:
	$(RUN) setup
	@if test -f results/seed.json; then $(RUN) verify; else $(RUN) seed; fi
test:
	python3 -c 'from pathlib import Path; import time; r=Path("results"); [(p.rename(p.with_name(p.stem+"-before-"+str(time.time_ns())+".json"))) for n in ("physical-placement.json", "recovery-history.json") if (p:=r/n).exists()]'
	$(RUN) ready
	$(RUN) verify
	python3 -c 'import json; from pathlib import Path; r=Path("results"); h=json.load(open(r/"recovery-history.json")); assert h["full_baseline"] and h["missing_acknowledged"]==0 and h["wrong_values_or_routing"]==0 and len(json.load(open(r/"physical-placement.json")))==36, "incomplete physical-copy verification"'
benchmark:
	python3 scripts/run_benchmark.py
write-leader-failure:
	python3 scripts/fault.py write-leader
failover:
	python3 scripts/fault.py process
disk-failure:
	python3 scripts/fault.py disk
recover:
	python3 scripts/fault.py recover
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
override OBSERVATION_BRIDGE := ../../../postgres/neon/kubernetes-statefulset/scripts/production_observations.py

.PHONY: guard-fault-scripts guard-observation-build build-observation-report check-observation-report
failover write-leader-failure disk-failure: guard-archive-state build-observation-report
recover: guard-archive-state guard-fault-scripts
guard-fault-scripts:
	@test -d scripts && test ! -L scripts || { echo 'Fault scripts must use the checkout directory' >&2; exit 1; }
	@for script in scripts/fault.py scripts/live_observer.py; do \
	  test -f "$$script" && test ! -L "$$script" || { echo "Expected a regular fault script: $$script" >&2; exit 1; }; \
	done
	@test "$$(readlink scripts/production_observations.py)" = "$(OBSERVATION_BRIDGE)" || { echo 'Expected the tracked observation bridge link' >&2; exit 1; }
	@repo=$$(cd ../.. && pwd -P) && bridge="$$repo/postgres/neon/kubernetes-statefulset/scripts" && \
	  actual=$$(cd "$$bridge" && pwd -P) && test "$$actual" = "$$bridge" && \
	  test -f "$$bridge/production_observations.py" && test ! -L "$$bridge/production_observations.py" || { echo 'Observation bridge must be a regular file in the checkout' >&2; exit 1; }
guard-observation-build: guard-fault-scripts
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
	python3 -m unittest discover -s tests -p 'test_production_observations.py'

include ../../tools/compose-archive.mk

.PHONY: guard-shard-recovery build-shard-recovery check-shard-recovery
failover write-leader-failure disk-failure recover: build-shard-recovery
guard-shard-recovery: guard-fault-scripts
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
