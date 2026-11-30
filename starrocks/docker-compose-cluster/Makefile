export PYTHONPATH := $(CURDIR)/scripts:$(CURDIR)/tests
SHELL := /bin/sh
COMPOSE_PROJECT_NAME := starrocks-orders
COUNT ?= 1000000
FAULT_BATCH_ROWS ?= 1000
FAULT_PAUSE_MS ?= 1000
FAULT_SERVICE ?=
export COMPOSE_PROJECT_NAME COUNT FAULT_BATCH_ROWS FAULT_PAUSE_MS FAULT_SERVICE
COMPOSE := docker compose -f docker-compose.json
RUN := $(COMPOSE) run --rm client
.NOTPARALLEL:
.PHONY: docker-up up test benchmark down status docker-down failover disk-failure chaos-fe-leader comparison-failover comparison-disk-failure chaos-keeper-leader test-production
docker-up: archive-completed-lifecycle
	$(MAKE) prepare-rust
	python3 scripts/config.py
	$(COMPOSE) build sr-fe-0 sr-be-0 client
	$(COMPOSE) up -d --no-deps sr-fe-0 sr-fe-1 sr-fe-2
	python3 scripts/ready.py
	$(COMPOSE) up -d --wait --wait-timeout 600
up:
	python3 scripts/ready.py all
	$(RUN) setup
	@if test -f results/seed.json; then $(RUN) verify; else $(RUN) seed; fi
test:
	python3 -c 'from pathlib import Path; import time; r=Path("results"); [(p.rename(p.with_name(p.stem+"-before-"+str(time.time_ns())+".json"))) for n in ("correctness.json", "recovery-history.json") if (p:=r/n).exists()]'
	$(RUN) verify
	python3 -c 'import json; from pathlib import Path; r=Path("results"); assert json.load(open(r/"correctness.json")); assert not list(r.glob("fault-*.jsonl")) or json.load(open(r/"recovery-history.json")), "missing fresh recovery reconciliation"'
benchmark:
	python3 scripts/run_benchmark.py
failover:
	python3 scripts/fault.py starrocks process
disk-failure:
	python3 scripts/fault.py starrocks disk
chaos-fe-leader:
	python3 scripts/fault.py starrocks leader
comparison-failover:
	python3 scripts/fault.py clickhouse process
comparison-disk-failure:
	python3 scripts/fault.py clickhouse disk
chaos-keeper-leader:
	python3 scripts/fault.py clickhouse leader
test-production:
	$(MAKE) test
	$(MAKE) failover
	$(MAKE) disk-failure
	$(MAKE) failover FAULT_SERVICE=sr-be-1
	$(MAKE) chaos-fe-leader
	$(MAKE) comparison-failover
	$(MAKE) comparison-disk-failure
	$(MAKE) comparison-failover FAULT_SERVICE=ch01
	$(MAKE) chaos-keeper-leader
	$(MAKE) test
down:
	$(RUN) drop
status:
	$(COMPOSE) ps
	$(COMPOSE) exec -T sr-fe-0 mysql -h 127.0.0.1 -P 9030 -u root -e 'SHOW FRONTENDS; SHOW BACKENDS;'
docker-down:
	$(COMPOSE) --profile tools down --volumes --remove-orphans
	docker image rm $(COMPOSE_PROJECT_NAME)-fe:dev $(COMPOSE_PROJECT_NAME)-be:dev $(COMPOSE_PROJECT_NAME)-client:dev
	rm -f docker-compose.json

CARGO ?= cargo
override OBSERVATION_SOURCE := scripts/observation-report
override OBSERVATION_BUILD := .build/observation-report
override OBSERVATION_LINK := ../../../greptimedb/docker-compose-cluster/scripts/observation-report
override OBSERVATION_BRIDGE := ../../../postgres/neon/kubernetes-statefulset/scripts/production_observations.py

.PHONY: guard-observation-build build-observation-report check-observation-report
failover disk-failure chaos-fe-leader comparison-failover comparison-disk-failure chaos-keeper-leader: guard-archive-state build-observation-report
guard-observation-build:
	@test ! -L scripts && test -f scripts/fault.py && test ! -L scripts/fault.py || { echo 'Expected the local fault controller' >&2; exit 1; }
	@test "$$(readlink "$(OBSERVATION_SOURCE)")" = "$(OBSERVATION_LINK)" && test "$$(readlink scripts/production_observations.py)" = "$(OBSERVATION_BRIDGE)" || { echo 'Expected the tracked observation reporter links' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(OBSERVATION_BUILD)" || { echo 'Observation reporter build paths must be real directories' >&2; exit 1; }
	@root=$$(cd ../.. && pwd -P) && source=$$(cd "$(OBSERVATION_SOURCE)" && pwd -P) && test "$$source" = "$$root/greptimedb/docker-compose-cluster/scripts/observation-report" || { echo 'Observation source escaped the checkout' >&2; exit 1; }
	@root=$$(cd ../.. && pwd -P) && bridge=$$(cd "scripts/$$(dirname "$(OBSERVATION_BRIDGE)")" && pwd -P) && test "$$bridge" = "$$root/postgres/neon/kubernetes-statefulset/scripts" && test -f "$$bridge/production_observations.py" && test ! -L "$$bridge/production_observations.py" || { echo 'Observation bridge escaped the checkout' >&2; exit 1; }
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

# Materialize only this example's declared tracked source links.
override CONTEXT_MANIFEST := context-preparer/Cargo.toml
override CONTEXT_TARGET := .build/context-preparer
.PHONY: guard-prepare-build prepare-rust check-prepare-rust
guard-prepare-build:
	@test -L context-preparer && test "$$(readlink context-preparer)" = ../context-preparer && test ! -L ../context-preparer || { echo 'Expected tracked StarRocks preparer source' >&2; exit 1; }
	@test "$$(cd context-preparer && pwd -P)" = "$$(cd .. && pwd -P)/context-preparer" || { echo 'Preparer source escaped checkout' >&2; exit 1; }
	@links=$$(find ../context-preparer -type l -print -quit) || exit 1; test -z "$$links" || { echo 'Refuse linked preparer inputs' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(CONTEXT_TARGET)" || { echo 'Refuse linked Cargo target ancestry' >&2; exit 1; }
	@if test -d "$(CONTEXT_TARGET)"; then links=$$(find "$(CONTEXT_TARGET)" -type l -print -quit) || exit 1; test -z "$$links" || { echo 'Refuse linked Cargo target files' >&2; exit 1; }; fi
prepare-rust: guard-prepare-build
	$(CARGO) run --locked --jobs 1 --manifest-path "$(CONTEXT_MANIFEST)" --target-dir "$(CONTEXT_TARGET)" -- mutable-orders docker
check-prepare-rust: guard-prepare-build
	$(CARGO) fmt --manifest-path "$(CONTEXT_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(CONTEXT_MANIFEST)" --target-dir "$(CONTEXT_TARGET)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(CONTEXT_MANIFEST)" --target-dir "$(CONTEXT_TARGET)" --all-targets -- -D warnings

include ../../tools/compose-archive.mk
