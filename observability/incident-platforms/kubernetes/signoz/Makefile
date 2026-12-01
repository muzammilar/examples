SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3.13
override PROJECT_DIR := $(shell pwd -P)
override CLUSTER_NAME := signoz-incident
override KUBECONFIG := $(PROJECT_DIR)/results/kubeconfig
override KUBECTL := kubectl --kubeconfig "$(KUBECONFIG)" --context kind-$(CLUSTER_NAME) -n incident-lab
override HELM := helm --kubeconfig "$(KUBECONFIG)" --kube-context kind-$(CLUSTER_NAME) -n incident-lab
override export INCIDENT_LAB_DIR := $(PROJECT_DIR)
export KUBECONFIG
.NOTPARALLEL:
.PHONY: kind-up up test full failover reconcile test-production down kind-down status preserve-stop
check:
	$(PYTHON) -m unittest discover -s tests -v
.PHONY: check
kind-up: check
	$(PYTHON) scripts/kind_lifecycle.py kind-up
up:
	$(PYTHON) scripts/kind_lifecycle.py up
status:
	$(KUBECTL) get pods,pvc
preserve-stop:
	$(PYTHON) scripts/kind_lifecycle.py preserve-stop
test full failover reconcile:
	$(PYTHON) scripts/workload.py $@
test-production:
	$(MAKE) test
	$(MAKE) failover
	$(MAKE) test
down:
	$(PYTHON) scripts/kind_lifecycle.py down
kind-down:
	$(PYTHON) scripts/kind_lifecycle.py kind-down

.PHONY: readiness-control
readiness-control: build-evidence
	$(PYTHON) scripts/bootstrap.py --admission-control

include ../deployment-tools/case-report.mk
