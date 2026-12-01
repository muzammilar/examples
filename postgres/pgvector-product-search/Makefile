export PYTHONPATH := $(CURDIR)/scripts:$(CURDIR)/tests
SHELL := /bin/sh
PYTHON ?= python3
MODE ?= cluster
ifeq ($(filter $(MODE),single cluster),)
$(error MODE must be single or cluster)
endif
RESULTS_DIR ?= results/production/$(MODE)
DOCUMENTS ?= 100000
QUERIES ?= 1000
SEED ?= 20261115
DURATION_SECONDS ?= 1800
UPDATE_BATCH ?= 10
NODE_DOWN_SECONDS ?= 45
export DISK_CASE
export MODE RESULTS_DIR DOCUMENTS QUERIES SEED DURATION_SECONDS UPDATE_BATCH NODE_DOWN_SECONDS
ifeq ($(MODE),single)
PG_NODES := single
SERVICES := single
else
PG_NODES := pg0,pg1,pg2
SERVICES := etcd0 etcd1 etcd2 pg0 pg1 pg2
endif
export PG_NODES
COMPOSE_FILE := $(CURDIR)/docker-compose.yml
COMPOSE_PROJECT_NAME := pgvector-product-search
export COMPOSE_FILE COMPOSE_PROJECT_NAME
COMPOSE := docker compose --file "$(COMPOSE_FILE)" --project-name $(COMPOSE_PROJECT_NAME) --profile $(MODE)
RUN := $(COMPOSE) run --rm --user $(shell id -u):$(shell id -g) tools
CONTROL := $(PYTHON) scripts/control.py
.NOTPARALLEL:
.PHONY: build run corpus docker-up up test check-controls benchmark failover replica-crash disk-failure resume-disk-recovery rebuilt-crash cold-reopen crash-reopen test-production status cli down docker-down
corpus:
	python3 scripts/corpus.py
build:
	python3 scripts/prepare_build.py
	$(COMPOSE) build tools inventory-workload
docker-up: corpus build
	$(CONTROL) preflight
	@mkdir -p "$(RESULTS_DIR)"
ifeq ($(MODE),cluster)
	$(COMPOSE) build pg0
endif
	$(COMPOSE) up -d --wait $(SERVICES)
run: up
up: build
	$(CONTROL) up
test: build-history-evidence build check-controls
	$(CONTROL) test
check-controls: build-history-evidence
	$(PYTHON) -m unittest test_controls test_replica_proofs test_history_evidence
benchmark: build
	$(CONTROL) benchmark
failover: build-history-evidence build
	$(CONTROL) primary-crash
replica-crash: build-history-evidence build
	$(CONTROL) replica-crash
disk-failure: build-history-evidence build
	$(CONTROL) disk-failure
resume-disk-recovery:
	$(CONTROL) resume-disk-recovery
rebuilt-crash: build-history-evidence build
	$(CONTROL) rebuilt-crash
cold-reopen: build-history-evidence build
	$(CONTROL) cold-reopen
crash-reopen: build-history-evidence build
	$(CONTROL) crash-reopen
test-production:
	$(MAKE) test
ifeq ($(MODE),cluster)
	$(MAKE) failover
	$(MAKE) replica-crash
	$(MAKE) disk-failure
	$(MAKE) rebuilt-crash
endif
	$(MAKE) cold-reopen
	$(MAKE) crash-reopen
	$(MAKE) test
status:
	$(COMPOSE) ps --all
	$(CONTROL) state
cli:
	$(COMPOSE) run --rm --entrypoint /bin/sh tools
down:
	$(CONTROL) down
docker-down:
	$(CONTROL) docker-down

# Host history observations only; native database and Go actor images unchanged.
CMAKE ?= cmake
.PHONY: guard-history-evidence build-history-evidence check-history-evidence
guard-history-evidence:
	@test ! -L scripts && test ! -L history-evidence && test ! -L .build && test ! -L .build/history-evidence || { echo 'Refuse linked history tool ancestry' >&2; exit 1; }
	@for source in scripts/control.py scripts/history_evidence.py; do test -f "$$source" && test ! -L "$$source" || exit 1; done
	@for directory in history-evidence .build/history-evidence; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || exit 1; \
	done
build-history-evidence: guard-history-evidence
	$(CMAKE) -S history-evidence -B .build/history-evidence -DCMAKE_BUILD_TYPE=Release
	$(CMAKE) --build .build/history-evidence --parallel 1
check-history-evidence: build-history-evidence
	$(PYTHON) -m unittest test_history_evidence
