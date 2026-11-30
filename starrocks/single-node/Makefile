export PYTHONPATH := $(CURDIR)/scripts:$(CURDIR)/tests
SHELL := /bin/sh
COMPOSE_PROJECT_NAME := starrocks-single
COUNT ?= 1000000
FAULT_BATCH_ROWS ?= 1000
FAULT_PAUSE_MS ?= 1000
export COMPOSE_PROJECT_NAME COUNT FAULT_BATCH_ROWS FAULT_PAUSE_MS
COMPOSE := docker compose -f docker-compose.json
RUN := $(COMPOSE) run --rm workload
.NOTPARALLEL:
.PHONY: docker-up up test benchmark status down docker-down
docker-up: archive-completed-lifecycle
	$(MAKE) prepare-rust
	python3 scripts/config.py
	$(COMPOSE) build sr-fe-0 sr-be-0 workload
	$(COMPOSE) up -d --no-deps sr-fe-0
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
	python3 -c 'from pathlib import Path; import time; p=Path("results/query-benchmark.json"); p.exists() and p.rename(p.with_name("query-benchmark-before-"+str(time.time_ns())+".json"))'
	$(RUN) benchmark
	python3 -c 'import json; d=json.load(open("results/query-benchmark.json")); assert len(d)==6 and all(v["samples"]==20 and v["errors"]==0 for v in d.values()), "incomplete benchmark results"'
	test -s results/query-benchmark.json
status:
	$(COMPOSE) ps
down:
	$(RUN) drop
docker-down:
	$(COMPOSE) --profile tools down --volumes --remove-orphans
	docker image rm $(COMPOSE_PROJECT_NAME)-fe:dev $(COMPOSE_PROJECT_NAME)-be:dev $(COMPOSE_PROJECT_NAME)-client:dev
	rm -rf .build config/generated docker-compose.json

# Materialize only this example's declared tracked source links.
CARGO ?= cargo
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
