SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3.13
export LAB_UID := $(shell id -u)
export COMPOSE_PROJECT_NAME := ozone-s3-recovery
export EXPERIMENT_COTENANCY := Only this local Ozone lab; prior labs stopped; shared Docker VM, not independent failure domains.
export OBJECTS ?= 512
export CONTROL_OBJECTS ?= 32
export PAYLOAD_BYTES ?= 262144
.NOTPARALLEL:
.PHONY: docker-up check up test down docker-down status preserve-stop om-failover datanode-loss replica-check rolling-restart report cli
check:
	$(PYTHON) scripts/lab.py check
docker-up:
	$(PYTHON) scripts/lab.py docker-up
up test om-failover datanode-loss replica-check rolling-restart: check
	$(PYTHON) scripts/observe.py $@-case PYTHON=$(PYTHON)
.PHONY: up-case test-case om-failover-case datanode-loss-case replica-check-case rolling-restart-case
up-case test-case om-failover-case datanode-loss-case replica-check-case rolling-restart-case:
	$(PYTHON) scripts/lab.py $(patsubst %-case,%,$@)
down docker-down status preserve-stop cli:
	$(PYTHON) scripts/lab.py $@

.PHONY: test-production
test-production:
	$(MAKE) test
	$(MAKE) om-failover
	$(MAKE) datanode-loss
	$(MAKE) test
	$(MAKE) replica-check

report:
	$(PYTHON) scripts/curate.py
