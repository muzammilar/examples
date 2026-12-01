export PYTHONPATH := $(CURDIR)/scripts:$(CURDIR)/tests
SHELL := /bin/sh
MODE ?= cluster
ifeq ($(filter $(MODE),single cluster sharded),)
$(error MODE must be single, cluster or sharded)
endif
RESULTS_DIR ?= results/production/$(MODE)
DOCUMENTS ?= 100000
QUERIES ?= 1000
SEED ?= 20261115
DURATION_SECONDS ?= 1800
UPDATE_BATCH ?= 10
UPDATE_CONCURRENCY ?= 4
CONTROLLER_DOWN_SECONDS ?= 180
ifeq ($(MODE),sharded)
NODE_DOWN_SECONDS ?= 60
CONTROL_MEMORY := 2g
IGNORE_MEMORY_FLOOR := true
else
NODE_DOWN_SECONDS ?= 180
CONTROL_MEMORY := 4g
IGNORE_MEMORY_FLOOR := false
endif
ifeq ($(MODE),single)
CONFIGSERVERS := vespa-products-node0.vespa-product-search-net
else
CONFIGSERVERS := vespa-products-node0.vespa-product-search-net,vespa-products-node1.vespa-product-search-net,vespa-products-node2.vespa-product-search-net
endif
export MODE RESULTS_DIR DOCUMENTS QUERIES SEED DURATION_SECONDS UPDATE_BATCH UPDATE_CONCURRENCY
export NODE_DOWN_SECONDS CONTROL_MEMORY IGNORE_MEMORY_FLOOR CONFIGSERVERS
CONTROL := python3 scripts/control.py
.NOTPARALLEL:
.PHONY: config corpus build docker-up up test check-controls failover controller-crash replica-crash disk-failure rebuilt-crash test-production cold-reopen crash-reopen report benchmark status down docker-down
config:
	python3 scripts/config.py
corpus:
	python3 scripts/corpus.py
build:
	python3 scripts/prepare_build.py
	docker compose build tools inventory-workload
docker-up: config
	$(CONTROL) docker-up
up:
	$(CONTROL) up
test: check-controls
	$(CONTROL) test
check-controls:
	python3 -m unittest test_controls
failover:
	$(CONTROL) crash
controller-crash:
	FAULT_SERVICE=controller NODE_DOWN_SECONDS=$(CONTROLLER_DOWN_SECONDS) $(CONTROL) crash
replica-crash:
	FAULT_SERVICE=replica $(CONTROL) crash
disk-failure:
	$(CONTROL) disk
rebuilt-crash:
	$(CONTROL) rebuilt-crash
test-production:
	$(MAKE) test
ifeq ($(MODE),single)
	$(MAKE) cold-reopen
	$(MAKE) crash-reopen
else
ifeq ($(MODE),sharded)
	$(MAKE) controller-crash
endif
	$(MAKE) failover
	$(MAKE) replica-crash
	$(MAKE) disk-failure
	$(MAKE) rebuilt-crash
	$(MAKE) cold-reopen
endif
	$(MAKE) test
cold-reopen:
	$(CONTROL) cold-reopen
crash-reopen:
	$(CONTROL) crash-reopen
report:
	python3 scripts/report.py
benchmark:
	$(CONTROL) benchmark
status:
	$(CONTROL) state
# Native application teardown and infrastructure teardown are separate operations.
down:
	$(CONTROL) down
docker-down:
	$(CONTROL) docker-down

# Host traffic summaries use the same source-bound checker for success/failure.
CMAKE ?= cmake
.PHONY: guard-traffic-evidence build-traffic-evidence check-traffic-evidence
up test failover controller-crash replica-crash disk-failure rebuilt-crash cold-reopen crash-reopen report check-controls: build-traffic-evidence
guard-traffic-evidence:
	@test ! -L scripts && test ! -L traffic-evidence && test ! -L .build && test ! -L .build/traffic-evidence || { echo 'Refuse linked traffic evidence ancestry' >&2; exit 1; }
	@for source in scripts/metrics.py scripts/traffic_evidence.py scripts/control.py; do test -f "$$source" && test ! -L "$$source" || exit 1; done
	@for directory in traffic-evidence .build/traffic-evidence; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || exit 1; \
	done
build-traffic-evidence: guard-traffic-evidence
	$(CMAKE) -S traffic-evidence -B .build/traffic-evidence -DCMAKE_BUILD_TYPE=Release
	$(CMAKE) --build .build/traffic-evidence --parallel 1
check-traffic-evidence: build-traffic-evidence
	python3 -m unittest test_traffic_evidence
check-controls: check-traffic-evidence
