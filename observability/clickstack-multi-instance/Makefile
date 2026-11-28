SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3.13
export LAB_UID := $(shell id -u)
export COMPOSE_PROJECT_NAME := obs-clickstack-multi-instance
.NOTPARALLEL:
.PHONY: check docker-up up test failover-app failover-collector down docker-down preserve-stop status
check:
	$(PYTHON) scripts/prepare.py
	$(PYTHON) -m unittest discover -s tests -v
	$(PYTHON) scripts/lab.py check
docker-up: check
	$(PYTHON) scripts/lab.py docker-up
up test full failover-app failover-collector failover-metadata query-failover:
	$(PYTHON) scripts/observe.py $@-case PYTHON=$(PYTHON)
.PHONY: up-case test-case full-case failover-app-case failover-collector-case query-failover-case
up-case test-case full-case failover-app-case failover-collector-case failover-metadata-case query-failover-case:
	$(PYTHON) scripts/lab.py $(patsubst %-case,%,$@)
down docker-down preserve-stop status:
	$(PYTHON) scripts/lab.py $@

.PHONY: test-production full query-failover
test-production:
	$(MAKE) test
	$(MAKE) full
	$(MAKE) failover-app
	$(MAKE) query-failover
	$(MAKE) failover-metadata
	$(MAKE) failover-collector

.PHONY: failover-metadata failover-metadata-case
