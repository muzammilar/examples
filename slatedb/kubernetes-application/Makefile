SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3.13
CLUSTER_NAME := slatedb-application
KUBECONFIG := $(CURDIR)/results/kubeconfig
KUBECTL := $(CURDIR)/.build/bin/kubectl --kubeconfig $(KUBECONFIG) --context kind-$(CLUSTER_NAME) -n slatedb-lab
export KUBECONFIG KUBECTL CLUSTER_NAME
export ROWS ?= 100000
export BATCH_SIZE ?= 128
export RUN
.NOTPARALLEL:
.PHONY: check
check:
	$(PYTHON) -m unittest discover -s tests -p 'test_*.py'
.PHONY: kind-up up test benchmark failover backend-restart down kind-down status test-production reconcile-pre-input report
kind-up up test benchmark failover backend-restart down kind-down status reconcile-pre-input:
	$(PYTHON) scripts/lab.py $@
test-production:
	$(MAKE) test
	$(MAKE) failover
	$(MAKE) backend-restart
	$(MAKE) test

report:
	$(PYTHON) scripts/curate.py
