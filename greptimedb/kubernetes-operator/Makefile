override PROJECT_DIR := $(shell pwd -P)
override PYTHONPATH := $(PROJECT_DIR)/scripts:$(PROJECT_DIR)/tests
export PYTHONPATH
SHELL := /bin/sh
override CLUSTER_NAME := greptime-operator
override KUBECONFIG := $(PROJECT_DIR)/results/kubeconfig
override HELM_CONFIG_HOME := $(PROJECT_DIR)/results/helm/config
override HELM_CACHE_HOME := $(PROJECT_DIR)/results/helm/cache
override HELM_DATA_HOME := $(PROJECT_DIR)/results/helm/data
export KUBECONFIG HELM_CONFIG_HOME HELM_CACHE_HOME HELM_DATA_HOME
override KUBECTL := kubectl --kubeconfig "$(KUBECONFIG)" --context kind-$(CLUSTER_NAME)
override HELM := helm --kubeconfig "$(KUBECONFIG)" --kube-context kind-$(CLUSTER_NAME)
override NAMESPACE := greptime-lab
SUPPORT_PROJECT := greptime-kind-support
SUPPORT := $(MAKE) -C dependencies COMPOSE_PROJECT_NAME=$(SUPPORT_PROJECT) GARAGE_CONFIG_DIR="$(PROJECT_DIR)/config/generated" RESULTS_DIR="$(PROJECT_DIR)/results/support"
DB_VERSION ?= v1.3.1
export DB_VERSION
ifeq (,$(filter $(DB_VERSION),v1.3.0 v1.3.1))
$(error DB_VERSION must be pinned v1.3.0 or v1.3.1)
endif
SERIES ?= 10000
POINTS ?= 100
LOGS ?= 1000000
export SERIES POINTS LOGS
override RUN := $(KUBECTL) -n $(NAMESPACE) exec client -- client
.NOTPARALLEL:
.PHONY: kind-up up test benchmark status cli down kind-down scale-out scale-in failover disk-failure scale-up scale-down rolling-restart chaos-node chaos-operator chaos-wal-quorum test-production
kind-up: archive-lifecycle-rust prepare-rust
	python3 scripts/config.py
	$(SUPPORT) dependencies
	docker pull greptime/greptimedb:$(DB_VERSION)
	@kind get clusters | rg -qx '$(CLUSTER_NAME)' || kind create cluster --name $(CLUSTER_NAME) --image kindest/node:v1.34.0 --config kind-config.json
	@for node in $$(kind get nodes --name $(CLUSTER_NAME)); do docker network connect --gw-priority -1 $(SUPPORT_PROJECT)_default $$node || docker network inspect $(SUPPORT_PROJECT)_default --format '{{range .Containers}}{{println .Name}}{{end}}' | rg -qx "$$node"; done
	python3 scripts/pin_node_ips.py
	python3 scripts/load_image.py greptime-kind-support-client:dev greptime/greptimedb:$(DB_VERSION)
up test benchmark down kind-down scale-out scale-in failover disk-failure scale-up scale-down rolling-restart chaos-node chaos-operator chaos-wal-quorum drain chaos-network chaos-oom chaos-cpu upgrade: guard-archive-state
guard-archive-state:
	@test ! -L results || { echo 'Results must be a real directory'; exit 1; }
	@test ! -e results/.archive-pending && test ! -L results/.archive-pending || { echo 'Pending archive: resume with make archive-lifecycle-rust'; exit 1; }
up: build-wal-bootstrap
	python3 scripts/version_guard.py
	$(WAL_BOOTSTRAP) prepare
	python3 scripts/config.py endpoints
	$(HELM) upgrade --install greptime-operator https://github.com/GreptimeTeam/helm-charts/releases/download/greptimedb-operator-1.3.0/greptimedb-operator-1.3.0.tgz --namespace $(NAMESPACE) --values operator-values.yaml --wait --timeout 5m
	$(HELM) upgrade --install telemetry https://github.com/GreptimeTeam/helm-charts/releases/download/greptimedb-cluster-1.3.3/greptimedb-cluster-1.3.3.tgz --namespace $(NAMESPACE) --values values.yaml --set image.tag=$(DB_VERSION) --wait --timeout 10m
	$(KUBECTL) -n $(NAMESPACE) wait --for=condition=Ready greptimedbcluster/telemetry --timeout=600s
	$(KUBECTL) apply -f client.json
	$(KUBECTL) -n $(NAMESPACE) wait --for=condition=Ready pod/client --timeout=120s
	$(WAL_BOOTSTRAP) check
	python3 scripts/resilience.py pdb
	$(RUN) seed
test:
	python3 -c 'from pathlib import Path; import time; r=Path("results"); [(p.rename(p.with_name(p.stem+"-before-"+str(time.time_ns())+".json"))) for n in ("correctness.json", "recovery-history.json") if (p:=r/n).exists()]'
	$(RUN) verify
	python3 -c 'import json; from pathlib import Path; r=Path("results"); assert json.load(open(r/"correctness.json")); assert not list(r.glob("fault-*.jsonl")) or json.load(open(r/"recovery-history.json")), "missing fresh recovery reconciliation"'
benchmark:
	python3 -c 'from pathlib import Path; import time; p=Path("results/query-benchmark.json"); p.exists() and p.rename(p.with_name("query-benchmark-before-"+str(time.time_ns())+".json"))'
	$(RUN) benchmark
	python3 -c 'import json; d=json.load(open("results/query-benchmark.json")); assert len(d)==6 and all(v["requests"]==20 and v["request_errors"]==0 for v in d.values()), "incomplete benchmark results"'
scale-out:
	python3 scripts/scale.py out
scale-in:
	python3 scripts/scale.py in
failover:
	python3 scripts/fault.py process
disk-failure:
	python3 scripts/fault.py disk
scale-up scale-down:
	python3 scripts/operations.py $@
rolling-restart:
	python3 scripts/operations.py rolling
chaos-node:
	python3 scripts/operations.py node
chaos-operator:
	python3 scripts/operations.py operator
chaos-wal-quorum:
	python3 scripts/operations.py wal-quorum
test-production:
	$(MAKE) test
	$(MAKE) scale-out
	$(MAKE) scale-in
	$(MAKE) scale-up
	$(MAKE) scale-down
	$(MAKE) rolling-restart
	$(MAKE) failover
	$(MAKE) disk-failure
	$(MAKE) chaos-node
	$(MAKE) chaos-operator
	$(MAKE) chaos-wal-quorum
	$(MAKE) test-resilience
status:
	$(KUBECTL) -n $(NAMESPACE) get pods,greptimedbclusters
cli:
	$(KUBECTL) -n $(NAMESPACE) exec -it client -- /bin/sh
down:
	$(RUN) drop
	$(HELM) uninstall telemetry greptime-operator --namespace $(NAMESPACE)
	$(KUBECTL) delete namespace $(NAMESPACE) --wait=true
kind-down:
	kind delete cluster --name $(CLUSTER_NAME)
	$(SUPPORT) docker-down
	rm -f kind-config.json client.json results/kubeconfig
	rm -rf config/generated .build

# Local build context is generated from the tracked source link.
clean-build:
	rm -rf .build

# Reuse the tracked Rust tools with example-owned Cargo and build contexts.
CARGO ?= cargo
override WAL_BOOTSTRAP_MANIFEST := scripts/wal-bootstrap/Cargo.toml
override WAL_BOOTSTRAP_TARGET := .build/wal-bootstrap
override WAL_BOOTSTRAP := $(WAL_BOOTSTRAP_TARGET)/debug/greptime-wal-bootstrap
export WAL_CHECK
.PHONY: guard-wal-bootstrap-build build-wal-bootstrap check-wal-bootstrap replay-wal-bootstrap
guard-wal-bootstrap-build:
	@test ! -L scripts && test ! -L .build || { echo 'Expected local WAL controller source and build paths' >&2; exit 1; }
	@for directory in scripts/wal-bootstrap "$(WAL_BOOTSTRAP_TARGET)"; do \
	  test ! -L "$$directory" || exit 1; \
	  if test -d "$$directory"; then links=$$(find "$$directory" -type l -print -quit) && test -z "$$links" || exit 1; fi; \
	done
build-wal-bootstrap: guard-wal-bootstrap-build
	@$(CARGO) build --locked --jobs 1 --manifest-path "$(WAL_BOOTSTRAP_MANIFEST)" --target-dir "$(WAL_BOOTSTRAP_TARGET)"
check-wal-bootstrap: guard-wal-bootstrap-build
	$(CARGO) fmt --manifest-path "$(WAL_BOOTSTRAP_MANIFEST)" -- --check
	$(CARGO) test --locked --jobs 1 --manifest-path "$(WAL_BOOTSTRAP_MANIFEST)" --target-dir "$(WAL_BOOTSTRAP_TARGET)"
	$(CARGO) clippy --locked --jobs 1 --all-targets --manifest-path "$(WAL_BOOTSTRAP_MANIFEST)" --target-dir "$(WAL_BOOTSTRAP_TARGET)" -- -D warnings
replay-wal-bootstrap: build-wal-bootstrap
	@test -n "$$WAL_CHECK" || { echo 'Set WAL_CHECK to the retained WAL bootstrap receipt' >&2; exit 1; }
	@$(WAL_BOOTSTRAP) replay "$$WAL_CHECK"

override OBSERVATION_SOURCE := scripts/observation-report
override OBSERVATION_BUILD := .build/observation-report
.PHONY: build-observation-report check-observation-report guard-observation-build
failover disk-failure scale-out scale-in scale-up scale-down rolling-restart chaos-node chaos-operator chaos-wal-quorum drain chaos-network chaos-oom chaos-cpu upgrade: build-observation-report
guard-observation-build:
	@test -L "$(OBSERVATION_SOURCE)" && test "$$(readlink "$(OBSERVATION_SOURCE)")" = ../../docker-compose-cluster/scripts/observation-report || { echo 'Expected tracked observation reporter source link'; exit 1; }
	@test "$$(cd "$(OBSERVATION_SOURCE)" && pwd -P)" = "$$(cd .. && pwd -P)/docker-compose-cluster/scripts/observation-report" || { echo 'Observation reporter source escaped the tracked checkout path'; exit 1; }
	@test ! -L .build && test ! -L "$(OBSERVATION_BUILD)" || { echo 'Observation reporter build paths must be real directories'; exit 1; }
	@for directory in ../docker-compose-cluster/scripts/observation-report "$(OBSERVATION_BUILD)"; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo "Refuse linked reporter contents in $$directory"; exit 1; }; \
	done
build-observation-report: guard-observation-build
	$(CARGO) build --locked --jobs 1 --manifest-path "$(OBSERVATION_SOURCE)/Cargo.toml" --target-dir "$(OBSERVATION_BUILD)"
check-observation-report: guard-observation-build
	$(CARGO) test --locked --jobs 1 --manifest-path "$(OBSERVATION_SOURCE)/Cargo.toml" --target-dir "$(OBSERVATION_BUILD)"

override CONTEXT_MANIFEST := context-preparer/Cargo.toml
override CONTEXT_TARGET := .build/context-preparer
.PHONY: guard-prepare-build guard-archive-state archive-lifecycle-rust prepare-rust
guard-prepare-build:
	@test -L context-preparer && test "$$(readlink context-preparer)" = ../single-node/context-preparer || { echo 'Expected the tracked Greptime context-preparer source link'; exit 1; }
	@test "$$(cd context-preparer && pwd -P)" = "$$(cd .. && pwd -P)/single-node/context-preparer" || { echo 'Context-preparer source escaped the tracked checkout path'; exit 1; }
	@links=$$(find ../single-node/context-preparer -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Context-preparer source contains a linked path'; exit 1; }
	@test ! -L .build && test ! -L "$(CONTEXT_TARGET)" || { echo 'Build paths must be real directories'; exit 1; }
	@if test -d "$(CONTEXT_TARGET)"; then \
	  links=$$(find "$(CONTEXT_TARGET)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Cargo target contains a linked path'; exit 1; }; \
	fi
archive-lifecycle-rust: guard-prepare-build
	$(CARGO) run --locked --jobs 1 --manifest-path "$(CONTEXT_MANIFEST)" --target-dir "$(CONTEXT_TARGET)" --features archive --bin archive-lifecycle -- --kind '$(CLUSTER_NAME)' '$(SUPPORT_PROJECT)'
prepare-rust: guard-prepare-build
	$(CARGO) run --locked --jobs 1 --manifest-path "$(CONTEXT_MANIFEST)" --target-dir "$(CONTEXT_TARGET)"

.PHONY: drain chaos-network chaos-oom chaos-cpu upgrade test-resilience
drain:
	python3 scripts/resilience.py drain
chaos-network:
	python3 scripts/resilience.py partition
chaos-oom:
	python3 scripts/resilience.py oom
chaos-cpu:
	python3 scripts/resilience.py cpu
upgrade:
	python3 scripts/resilience.py upgrade
test-resilience:
	$(MAKE) drain
	$(MAKE) chaos-network
	$(MAKE) chaos-oom
	$(MAKE) chaos-cpu
	$(MAKE) test

.PHONY: check-controls check-operator-state lint-observation-report
check-controls: lint-observation-report check-observation-report check-operator-state check-disruption-state check-wal-bootstrap
check-operator-state: build-observation-report
	python3 -m unittest discover -s tests -p test_operator_state.py -v
	python3 -m unittest discover -s tests -p test_region_state.py -v
	python3 -m unittest discover -s tests -p test_acknowledgements.py -v

lint-observation-report: guard-observation-build
	$(CARGO) fmt --manifest-path "$(OBSERVATION_SOURCE)/Cargo.toml" -- --check
	$(CARGO) clippy --locked --jobs 1 --all-targets --manifest-path "$(OBSERVATION_SOURCE)/Cargo.toml" --target-dir "$(OBSERVATION_BUILD)" -- -D warnings

.PHONY: check-disruption-state
check-disruption-state: build-observation-report
	python3 -m unittest discover -s tests -p test_disruption_state.py -v
