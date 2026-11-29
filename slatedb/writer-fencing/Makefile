SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3.13
export LAB_UID := $(shell id -u)
export COMPOSE_PROJECT_NAME := slatedb-writer-fencing
export EXPERIMENT_COTENANCY := Only this local SlateDB/SeaweedFS lab; previous lab clusters stopped; one Docker VM, not independent hosts.
export ROWS ?= 100000
export CONTROL_ROWS ?= 10000
export PAYLOAD_BYTES ?= 1024
export BATCH_SIZE ?= 128
.NOTPARALLEL:
.PHONY: check docker-up up test failover down docker-down preserve-stop status test-production
check:
	./scripts/lab.sh check
docker-up: check
	./scripts/lab.sh docker-up
up test failover: check
	$(PYTHON) scripts/observe.py $@-case PYTHON=$(PYTHON)
.PHONY: up-case test-case failover-case
up-case test-case failover-case:
	./scripts/lab.sh $(patsubst %-case,%,$@)
down docker-down preserve-stop status:
	./scripts/lab.sh $@
test-production:
	$(MAKE) test
	$(MAKE) failover
	$(MAKE) test

.PHONY: report
report:
	$(PYTHON) scripts/curate.py
