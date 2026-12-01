SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
.NOTPARALLEL:
override PROJECT_DIR := $(shell pwd -P)
override CLUSTER := doris-kubernetes-operator
override KUBECONFIG := $(PROJECT_DIR)/results/kubeconfig
TMPDIR := $(PROJECT_DIR)/results/tmp
export KUBECONFIG TMPDIR
override KUBECTL := "$(PROJECT_DIR)/results/tools/kubectl" --kubeconfig "$(KUBECONFIG)" --context kind-$(CLUSTER)
REVISION ?= 1
NODES := $(CLUSTER)-worker $(CLUSTER)-worker2 $(CLUSTER)-worker3
FE := apache/doris:fe-4.0.8@sha256:390413325a93d9121768bda153ccaa3c7a8da4aa0fd2a466406cddc14a6399b2
BE := apache/doris:be-4.0.8@sha256:d911ae3826491598be4e383cba83011a266091b8fdc6c34c036280220cc4fea9
NODE_IMAGE := kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5
.PHONY: tools prepare kind-up build up test verify mutate status cli down kind-down
tools:
	mkdir -p results/tmp
	python3 scripts/tools.py
prepare: tools
	python3 scripts/prepare.py
	git check-ignore .build/orders-workload/main.go .build/operator/operator.yaml
kind-up: tools
	@if kind get clusters | grep -Fxq '$(CLUSTER)'; then test -s '$(KUBECONFIG)'; else python3 scripts/capacity.py create; kind create cluster --name $(CLUSTER) --image $(NODE_IMAGE) --config deploy/kind.yaml --wait 180s; fi
build: prepare
	docker build -f orders-workload/Dockerfile -t examples/doris-operator-orders:4.0.8 .build/orders-workload
up: build
	python3 scripts/capacity.py load
	docker image inspect '$(FE)' >/dev/null 2>&1 || docker pull '$(FE)'
	docker image inspect '$(BE)' >/dev/null 2>&1 || docker pull '$(BE)'
	docker tag '$(FE)' apache/doris:fe-4.0.8
	docker tag '$(BE)' apache/doris:be-4.0.8
	@for node in $(NODES); do python3 scripts/capacity.py worker $$node; python3 scripts/load_images.py $$node; done
	python3 scripts/capacity.py run
	$(KUBECTL) wait --for=condition=Ready nodes --all --timeout=60s
	$(KUBECTL) wait --for=condition=DiskPressure=false nodes --all --timeout=60s
	$(KUBECTL) apply --server-side -f results/operator-rendered.yaml
	$(KUBECTL) -n doris-lab rollout status deployment/doris-operator --timeout=180s
	$(KUBECTL) -n doris-lab create configmap orders-fe-config --from-file=config/fe.conf --dry-run=client -o yaml | $(KUBECTL) -n doris-lab apply -f -
	$(KUBECTL) -n doris-lab create configmap orders-be-config --from-file=config/be.conf --dry-run=client -o yaml | $(KUBECTL) -n doris-lab apply -f -
	$(KUBECTL) -n doris-lab apply -f deploy/cluster.yaml
	$(KUBECTL) -n doris-lab wait --for=create statefulset/orders-fe --timeout=120s
	$(KUBECTL) -n doris-lab rollout status statefulset/orders-fe --timeout=300s
	$(KUBECTL) -n doris-lab wait --for=create statefulset/orders-be --timeout=180s
	$(KUBECTL) -n doris-lab rollout status statefulset/orders-be --timeout=300s
	python3 scripts/readiness.py
	python3 scripts/workload.py setup
test: build-resource-report
	python3 scripts/workload.py seed
	$(MAKE) verify
verify: build-resource-report
	python3 scripts/workload.py verify $(REVISION) 0
	python3 scripts/workload.py verify $(REVISION) 1
	python3 scripts/workload.py verify $(REVISION) 2
	python3 scripts/topology.py
mutate: build-resource-report
	python3 scripts/workload.py mutate
	python3 scripts/workload.py verify 2 0
	python3 scripts/workload.py verify 2 1
	python3 scripts/workload.py verify 2 2
	python3 scripts/topology.py
status:
	$(KUBECTL) -n doris-lab get pods,dorisclusters,pvc -o wide
cli:
	$(KUBECTL) -n doris-lab exec -it orders-fe-0 -- mysql -h127.0.0.1 -P9030 -uroot
down:
	$(KUBECTL) -n doris-lab delete doriscluster orders --ignore-not-found --wait=true --timeout=180s
	$(KUBECTL) delete namespace doris-lab --ignore-not-found --wait=true --timeout=180s
kind-down:
	kind delete cluster --name $(CLUSTER)
	rm -f '$(KUBECONFIG)'
	@if docker image inspect examples/doris-operator-orders:4.0.8 >/dev/null 2>&1; then docker image rm examples/doris-operator-orders:4.0.8; fi
	@test -z "$$(docker ps -aq --filter label=io.x-k8s.kind.cluster=$(CLUSTER))"

.PHONY: backend-restart operator-restart test-production
backend-restart: build-resource-report
	python3 scripts/recovery.py backend $(REVISION)
operator-restart: build-resource-report
	python3 scripts/recovery.py operator $(REVISION)
test-production:
	$(MAKE) test
	$(MAKE) backend-restart
	$(MAKE) operator-restart

# Saved evidence only; these targets do not contact Kubernetes or Docker.
PYTHON ?= python3
.PHONY: report guard-resource-report build-resource-report check-resource-report
report: build-resource-report
	$(PYTHON) scripts/report.py
guard-resource-report:
	@test ! -L scripts && test ! -L scripts/report.py && test ! -L scripts/resource_evidence.py && test ! -L scripts/topology.py && test ! -L scripts/recovery.py && test ! -L resource-report && test ! -L .build && test ! -L .build/resource-report || { echo 'Refuse linked resource reporter ancestry' >&2; exit 1; }
	@for directory in resource-report .build/resource-report; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo 'Refuse linked resource reporter files' >&2; exit 1; }; \
	done
build-resource-report: guard-resource-report
	cmake -S resource-report -B .build/resource-report -DCMAKE_BUILD_TYPE=Release
	cmake --build .build/resource-report --parallel 1
check-resource-report: build-resource-report
	PYTHONPATH=scripts $(PYTHON) -m unittest discover -s tests -p test_resource_report.py

.PHONY: check-topology check-recovery
check-topology: build-resource-report
	PYTHONPATH=scripts $(PYTHON) -m unittest discover -s tests -p test_topology.py
check-recovery: build-resource-report
	PYTHONPATH=scripts $(PYTHON) -m unittest discover -s tests -p test_recovery.py

.PHONY: check-report-curation
check-report-curation: build-resource-report
	PYTHONPATH=scripts:tests $(PYTHON) -m unittest discover -s tests -p test_report_curation.py
