SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3.13
export LAB_UID := $(shell id -u)
export COMPOSE_PROJECT_NAME := pinot-delivery-status
export EXPERIMENT_COTENANCY := Only this local Pinot delivery lab; prior labs stopped; shared Docker VM, not independent hosts.
export ROWS ?= 100000
export CONTROL_ROWS ?= 10000
.NOTPARALLEL:
.PHONY: check check-report docker-up up test failover down docker-down status preserve-stop test-production benchmark
check: check-report
	$(PYTHON) scripts/lab.py check
check-report:
	$(PYTHON) -m unittest discover -s tests
docker-up: check
	$(PYTHON) scripts/lab.py docker-up
up test failover benchmark: check
	$(PYTHON) scripts/observe.py $@-case PYTHON=$(PYTHON)
.PHONY: up-case test-case failover-case benchmark-case
up-case test-case failover-case benchmark-case:
	$(PYTHON) scripts/lab.py $(patsubst %-case,%,$@)
down docker-down status preserve-stop:
	$(PYTHON) scripts/lab.py $@
test-production:
	$(MAKE) test
	$(MAKE) failover
	$(MAKE) test

.PHONY: report
report:
	$(PYTHON) scripts/curate.py
