SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
COMPOSE := docker compose --project-name orders-cdc-analytics
export COMPOSE_PROJECT_NAME := orders-cdc-analytics
PYTHON ?= python3
ORDER_COUNT ?= 1000000
CUSTOMER_COUNT ?= 10000
export ORDER_COUNT CUSTOMER_COUNT
.NOTPARALLEL:
.PHONY: check docker-up up test verify worker-failure delete-test verify-replicas test-production resources status cli down docker-down
check:
	$(COMPOSE) build orders
docker-up:
	$(PYTHON) scripts/lifecycle.py docker-up
up:
	$(PYTHON) scripts/lifecycle.py up
test:
	$(PYTHON) scripts/lifecycle.py test
verify:
	$(PYTHON) scripts/lifecycle.py verify
worker-failure:
	$(PYTHON) scripts/worker_failure.py
delete-test:
	$(PYTHON) scripts/lifecycle.py delete-test
verify-replicas:
	$(PYTHON) scripts/lifecycle.py verify-replicas
test-production:
	$(MAKE) verify
	$(MAKE) worker-failure
	$(MAKE) delete-test
	$(MAKE) verify-replicas
	$(MAKE) verify-routing
resources:
	$(PYTHON) scripts/resources.py
status:
	$(COMPOSE) ps
cli:
	$(COMPOSE) exec fe1 mysql -h127.0.0.1 -P9030 -uroot
down:
	$(PYTHON) scripts/lifecycle.py down
docker-down:
	$(PYTHON) scripts/lifecycle.py docker-down

.PHONY: benchmark
benchmark:
	$(PYTHON) scripts/benchmark.py

.PHONY: resume-up
resume-up:
	$(PYTHON) scripts/lifecycle.py resume-up

.PHONY: replay dimension-test
replay:
	$(PYTHON) scripts/replay.py
dimension-test:
	$(PYTHON) scripts/lifecycle.py dimension-test

.PHONY: verify-routing
verify-routing:
	$(PYTHON) scripts/routing.py

.PHONY: repair-connect-topics
repair-connect-topics:
	$(PYTHON) scripts/connect_replication.py

.PHONY: report
report: build-resource-evidence
	$(PYTHON) scripts/curate.py

# Shared tracked sources; every example owns its generated executable and state.
override RESOURCE_SOURCE := resource-evidence
override RESOURCE_BUILD := .build/resource-evidence
override RESOURCE_SOURCE_LINK := ../mysql-flink-clickhouse-airflow/resource-evidence
override RESOURCE_BRIDGE_LINK := ../../mysql-flink-clickhouse-airflow/scripts/resource_report.py
.PHONY: guard-resource-evidence build-resource-evidence check-resource-evidence
guard-resource-evidence:
	@test ! -L scripts && test -f scripts/curate.py && test ! -L scripts/curate.py && test -f scripts/resource_report.py && test ! -L scripts/resource_report.py || { echo 'Expected real local resource controller files' >&2; exit 1; }
	@test "$$(readlink "$(RESOURCE_SOURCE)")" = "$(RESOURCE_SOURCE_LINK)" && test "$$(readlink scripts/resource_evidence.py)" = "$(RESOURCE_BRIDGE_LINK)" || { echo 'Expected the tracked resource reducer links' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(RESOURCE_BUILD)" || { echo 'Resource reducer build paths must be real directories' >&2; exit 1; }
	@source=$$(cd "$(RESOURCE_SOURCE)" && pwd -P) && test "$$source" = "$$(cd .. && pwd -P)/mysql-flink-clickhouse-airflow/resource-evidence" || { echo 'Resource reducer source escaped the checkout' >&2; exit 1; }
	@for directory in "$(RESOURCE_SOURCE)/" "$(RESOURCE_BUILD)"; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo "Refuse linked reducer contents in $$directory" >&2; exit 1; }; \
	done
build-resource-evidence: guard-resource-evidence
	cmake -S "$(RESOURCE_SOURCE)" -B "$(RESOURCE_BUILD)" -DCMAKE_BUILD_TYPE=Release
	cmake --build "$(RESOURCE_BUILD)" --parallel 1
check-resource-evidence: build-resource-evidence
	CDC_CHECK_RESOURCE_EVIDENCE=1 $(PYTHON) -m unittest discover -s tests -p test_resource_report.py

# Project publishers share this lab's source and build, never another fixture.
.PHONY: guard-project-report build-project-report check-project-report
guard-project-report:
	@test ! -L scripts && test ! -L project-report && test ! -L .build && test ! -L .build/project-report || { echo 'Refuse linked project report ancestry' >&2; exit 1; }
	@for directory in project-report .build/project-report; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || exit 1; \
	done
build-project-report: guard-project-report
	cmake -S project-report -B .build/project-report -DCMAKE_BUILD_TYPE=Release
	cmake --build .build/project-report --parallel 1
check-project-report: build-project-report build-resource-evidence
	PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=scripts $(PYTHON) -m unittest discover -s tests -p test_project_report.py
