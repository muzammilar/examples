SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3.13
CLUSTER_NAME := pinot-helm
KUBECONFIG := $(CURDIR)/results/kubeconfig
KUBECTL := $(CURDIR)/.build/bin/kubectl --kubeconfig $(KUBECONFIG) --context kind-$(CLUSTER_NAME) -n pinot-lab
HELM := helm --kubeconfig $(KUBECONFIG) --kube-context kind-$(CLUSTER_NAME) --namespace pinot-lab
export HELM_CACHE_HOME := $(CURDIR)/.build/helm/cache
export HELM_CONFIG_HOME := $(CURDIR)/.build/helm/config
export HELM_DATA_HOME := $(CURDIR)/.build/helm/data
export LAB_NAMESPACE := pinot-lab
export MEASURE_NODES := $(CLUSTER_NAME)-worker,$(CLUSTER_NAME)-worker2,$(CLUSTER_NAME)-worker3
export CLUSTER_NAME KUBECONFIG KUBECTL HELM
export ROWS ?= 100000
export SMALL_ROWS ?= 1000
export REPEATS ?= 3
.NOTPARALLEL:
.PHONY: build kind-up up test benchmark failover down kind-down status test-production report
build kind-up up test benchmark failover down kind-down status:
	$(PYTHON) scripts/lab.py $@
test-production:
	$(MAKE) test
	$(MAKE) failover
	$(MAKE) test
report:
	$(PYTHON) scripts/curate.py
