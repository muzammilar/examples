SHELL := /bin/sh
override PROJECT_DIR := $(shell pwd -P)
override PYTHONPATH := $(PROJECT_DIR)/scripts:$(PROJECT_DIR)/tests
override CLUSTER_NAME := starrocks-operator
override KUBECONFIG := $(PROJECT_DIR)/results/kubeconfig
export PYTHONPATH KUBECONFIG
override KUBECTL := kubectl --kubeconfig "$(KUBECONFIG)" --context kind-$(CLUSTER_NAME) -n starrocks-lab
override HELM := helm --kubeconfig "$(KUBECONFIG)" --kube-context kind-$(CLUSTER_NAME)
COUNT ?= 1000000
FAULT_BATCH_ROWS ?= 1000
FAULT_PAUSE_MS ?= 1000
export COUNT FAULT_BATCH_ROWS FAULT_PAUSE_MS
override RUN := $(KUBECTL) exec orders-workload -- client
OPERATIONS := scale-out scale-in scale-up scale-down rolling-restart failover chaos-fe-leader chaos-node chaos-operator disk-failure chaos-network chaos-write-quorum drain-test
.NOTPARALLEL:
.PHONY: kind-up up test benchmark status down kind-down test-production $(OPERATIONS)
kind-up:
	python3 scripts/lifecycle.py starrocks-operator-support starrocks-operator
	$(MAKE) prepare-rust
	docker build -t starrocks-operator-workload:dev .build/mutable-orders
	docker pull starrocks/fe-ubuntu:4.1.7
	docker pull starrocks/be-ubuntu:4.1.7
	docker pull starrocks/operator:v1.11.8
	python3 scripts/config.py
	@kind get clusters | rg -qx '$(CLUSTER_NAME)' || kind create cluster --name $(CLUSTER_NAME) --image kindest/node:v1.34.0 --config kind-config.json
	python3 scripts/load_images.py
up: guard-operation-scripts build-operation-evidence
	python3 -c 'from operation_evidence import OperationEvidence; OperationEvidence()'
	$(HELM) upgrade --install orders-operator https://github.com/StarRocks/starrocks-kubernetes-operator/releases/download/v1.11.8/operator-1.11.8.tgz --namespace starrocks-lab --create-namespace --values operator-values.yaml --wait --timeout 5m
	$(KUBECTL) apply -f cluster.json
	$(KUBECTL) rollout status statefulset/orders-fe --timeout=600s
	$(KUBECTL) rollout status statefulset/orders-be --timeout=600s
	$(KUBECTL) apply -f workload.json
	$(KUBECTL) wait --for=condition=Ready pod/orders-workload --timeout=120s
	python3 scripts/operations.py ready
	$(RUN) setup
	@if test -f results/seed.json; then $(RUN) verify; else $(RUN) seed; fi
test:
	python3 -c 'from pathlib import Path; import time; r=Path("results"); [(p.rename(p.with_name(p.stem+"-before-"+str(time.time_ns())+".json"))) for n in ("correctness.json", "recovery-history.json") if (p:=r/n).exists()]'
	$(RUN) verify
	python3 -c 'import json; from pathlib import Path; r=Path("results"); assert json.load(open(r/"correctness.json")); assert not list(r.glob("fault-*.jsonl")) or json.load(open(r/"recovery-history.json")), "missing fresh recovery reconciliation"'
benchmark:
	python3 -c 'from pathlib import Path; import time; p=Path("results/query-benchmark.json"); p.exists() and p.rename(p.with_name("query-benchmark-before-"+str(time.time_ns())+".json"))'
	$(RUN) benchmark
	python3 -c 'import json; d=json.load(open("results/query-benchmark.json")); assert len(d)==3 and all(v["samples"]==20 and v["errors"]==0 for v in d.values()), "incomplete benchmark results"'
	test -s results/query-benchmark.json
$(OPERATIONS): build-observation-report build-operation-evidence
	python3 scripts/operations.py $@
test-production: build-observation-report build-operation-evidence
	python3 -c 'from operation_evidence import OperationEvidence; OperationEvidence()'
	python3 -c 'from production_observations import require_reporter; require_reporter()'
	$(MAKE) test
	$(MAKE) scale-out
	$(MAKE) scale-in
	$(MAKE) scale-up
	$(MAKE) scale-down
	$(MAKE) rolling-restart
	$(MAKE) failover
	$(MAKE) chaos-fe-leader
	$(MAKE) chaos-node
	$(MAKE) chaos-operator
	$(MAKE) chaos-network
	$(MAKE) chaos-write-quorum
	$(MAKE) drain-test
	$(MAKE) disk-failure
	$(MAKE) test
status:
	$(KUBECTL) get pods,pvc,starrockscluster,pdb
down:
	$(RUN) drop
	$(KUBECTL) delete starrockscluster orders --wait=true --timeout=180s
	$(HELM) uninstall orders-operator --namespace starrocks-lab
	$(KUBECTL) delete namespace starrocks-lab --wait=true
kind-down:
	kind delete cluster --name $(CLUSTER_NAME)
	docker image rm starrocks-operator-workload:dev
	rm -rf .build kind-config.json cluster.json workload.json results/kubeconfig

CARGO ?= cargo
override OBSERVATION_SOURCE := scripts/observation-report
override OBSERVATION_BUILD := .build/observation-report
override OBSERVATION_LINK := ../../../greptimedb/docker-compose-cluster/scripts/observation-report
override OBSERVATION_BRIDGE := ../../../postgres/neon/kubernetes-statefulset/scripts/production_observations.py

.PHONY: guard-operation-scripts guard-observation-build build-observation-report check-observation-report
guard-operation-scripts:
	@test -d scripts && test ! -L scripts || { echo 'Operation scripts must use the checkout directory' >&2; exit 1; }
	@for script in scripts/operations.py scripts/live_observer.py; do \
	  test -f "$$script" && test ! -L "$$script" || { echo "Expected a regular operation script: $$script" >&2; exit 1; }; \
	done
	@test "$$(readlink scripts/production_observations.py)" = "$(OBSERVATION_BRIDGE)" || { echo 'Expected the tracked observation bridge link' >&2; exit 1; }
	@repo=$$(cd ../.. && pwd -P) && bridge="$$repo/postgres/neon/kubernetes-statefulset/scripts" && \
	  actual=$$(cd "$$bridge" && pwd -P) && test "$$actual" = "$$bridge" && \
	  test -f "$$bridge/production_observations.py" && test ! -L "$$bridge/production_observations.py" || { echo 'Observation bridge must be a regular file in the checkout' >&2; exit 1; }
guard-observation-build: guard-operation-scripts
	@test "$$(readlink "$(OBSERVATION_SOURCE)")" = "$(OBSERVATION_LINK)" || { echo 'Expected the tracked observation reporter source link' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(OBSERVATION_BUILD)" || { echo 'Observation reporter build paths must be real directories' >&2; exit 1; }
	@source=$$(cd "$(OBSERVATION_SOURCE)" && pwd -P) && test "$$source" = "$$(cd ../.. && pwd -P)/greptimedb/docker-compose-cluster/scripts/observation-report" || { echo 'Observation source escaped the checkout' >&2; exit 1; }
	@for directory in "$(OBSERVATION_SOURCE)/" "$(OBSERVATION_BUILD)"; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo "Refuse linked reporter contents in $$directory" >&2; exit 1; }; \
	done
build-observation-report: guard-observation-build
	$(CARGO) build --locked --jobs 1 --manifest-path "$(OBSERVATION_SOURCE)/Cargo.toml" --target-dir "$(OBSERVATION_BUILD)"
check-observation-report: build-observation-report build-operation-evidence
	$(CARGO) fmt --manifest-path "$(OBSERVATION_SOURCE)/Cargo.toml" -- --check
	$(CARGO) clippy --locked --jobs 1 --all-targets --manifest-path "$(OBSERVATION_SOURCE)/Cargo.toml" --target-dir "$(OBSERVATION_BUILD)" -- -D warnings
	$(CARGO) test --locked --jobs 1 --manifest-path "$(OBSERVATION_SOURCE)/Cargo.toml" --target-dir "$(OBSERVATION_BUILD)"
	python3 -m unittest discover -s tests -p 'test_production_observations.py'

# Materialize only this example's declared tracked source links.
override CONTEXT_MANIFEST := context-preparer/Cargo.toml
override CONTEXT_TARGET := .build/context-preparer
.PHONY: guard-prepare-build prepare-rust check-prepare-rust
guard-prepare-build:
	@test -L context-preparer && test "$$(readlink context-preparer)" = ../context-preparer && test ! -L ../context-preparer || { echo 'Expected tracked StarRocks preparer source' >&2; exit 1; }
	@test "$$(cd context-preparer && pwd -P)" = "$$(cd .. && pwd -P)/context-preparer" || { echo 'Preparer source escaped checkout' >&2; exit 1; }
	@links=$$(find ../context-preparer -type l -print -quit) || exit 1; test -z "$$links" || { echo 'Refuse linked preparer inputs' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(CONTEXT_TARGET)" || { echo 'Refuse linked Cargo target ancestry' >&2; exit 1; }
	@if test -d "$(CONTEXT_TARGET)"; then links=$$(find "$(CONTEXT_TARGET)" -type l -print -quit) || exit 1; test -z "$$links" || { echo 'Refuse linked Cargo target files' >&2; exit 1; }; fi
prepare-rust: guard-prepare-build
	$(CARGO) run --locked --jobs 1 --manifest-path "$(CONTEXT_MANIFEST)" --target-dir "$(CONTEXT_TARGET)" -- mutable-orders
check-prepare-rust: guard-prepare-build
	$(CARGO) fmt --manifest-path "$(CONTEXT_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(CONTEXT_MANIFEST)" --target-dir "$(CONTEXT_TARGET)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(CONTEXT_MANIFEST)" --target-dir "$(CONTEXT_TARGET)" --all-targets -- -D warnings

# Pure native membership, placement and unaffected-member admission.
override OPERATION_MANIFEST := scripts/operation-evidence/Cargo.toml
override OPERATION_BUILD := .build/operation-evidence
.PHONY: guard-operation-evidence build-operation-evidence check-operation-evidence
guard-operation-evidence:
	@test -d scripts && test ! -L scripts && test ! -L scripts/operations.py && test ! -L scripts/operation_evidence.py && test ! -L scripts/operation-evidence && test ! -L .build && test ! -L "$(OPERATION_BUILD)" || { echo 'Refuse linked operation evidence source/build ancestry' >&2; exit 1; }
	@for directory in scripts/operation-evidence "$(OPERATION_BUILD)"; do \
	  if test -d "$$directory"; then \
	    links=$$(find "$$directory" -type l -print -quit) || exit 1; \
	    test -z "$$links" || { echo 'Refuse linked operation evidence inputs' >&2; exit 1; }; \
	  fi; \
	done
build-operation-evidence: guard-operation-evidence
	$(CARGO) build --locked --jobs 1 --manifest-path "$(OPERATION_MANIFEST)" --target-dir "$(OPERATION_BUILD)"
check-operation-evidence: build-operation-evidence
	$(CARGO) fmt --manifest-path "$(OPERATION_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(OPERATION_MANIFEST)" --target-dir "$(OPERATION_BUILD)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(OPERATION_MANIFEST)" --target-dir "$(OPERATION_BUILD)" --all-targets -- -D warnings
	STARROCKS_OPERATION_EVIDENCE_REQUIRED=1 PYTHONDONTWRITEBYTECODE=1 python3 -m unittest test_operation_evidence
