SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
CLUSTER_NAME := ozone-statefulset
export KUBECONFIG := $(CURDIR)/results/kubeconfig
export KUBE_CONTEXT := kind-$(CLUSTER_NAME)
export KUBECTL := $(CURDIR)/.build/bin/kubectl --kubeconfig $(KUBECONFIG) --context $(KUBE_CONTEXT) -n ozone-lab
export GOCACHE := $(CURDIR)/.build/go-cache
export GOTOOLCHAIN := local
export OBJECTS ?= 128
export FAULT_OBJECTS ?= 256
export REPEATS ?= 3
.NOTPARALLEL:
.PHONY: check build kind-up up test benchmark om-failover datanode-loss down kind-down status test-production report recover
.build/controller: $(wildcard controller/*.go) controller/go.mod
	mkdir -p .build results
	cd controller && go vet ./... && go test ./... && go build -o ../.build/controller .
check: .build/controller
build kind-up up test benchmark om-failover datanode-loss down kind-down status report recover: .build/controller
	.build/controller $@
test-production:
	$(MAKE) test
	$(MAKE) om-failover
	$(MAKE) datanode-loss
	$(MAKE) test
