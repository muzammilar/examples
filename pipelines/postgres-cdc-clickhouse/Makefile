SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3
COMPOSE := docker compose --project-name postgres-cdc-clickhouse
export COMPOSE_PROJECT_NAME := postgres-cdc-clickhouse
ORDER_COUNT ?= 1000000
CUSTOMER_COUNT ?= 10000
export ORDER_COUNT CUSTOMER_COUNT
.NOTPARALLEL:
.PHONY: check docker-up up test snapshot-recovery test-production verify status cli down docker-down report initialize remove
check:
	$(PYTHON) -m unittest discover -s tests
	$(COMPOSE) config --quiet
	$(COMPOSE) build orders-workload
docker-up: check
	$(PYTHON) scripts/control.py docker-up
up:
	$(PYTHON) scripts/observe.py initialize PYTHON=$(PYTHON)
initialize:
	$(PYTHON) scripts/control.py up
test: build-correctness-evidence
	$(PYTHON) scripts/observe.py snapshot-recovery PYTHON=$(PYTHON)
snapshot-recovery: build-correctness-evidence
	$(PYTHON) scripts/control.py test
test-production: test
verify: build-correctness-evidence
	$(PYTHON) scripts/control.py verify
status:
	$(COMPOSE) ps --all
cli:
	$(COMPOSE) exec ch1 clickhouse-client --user lab --password local-control-only
down: build-correctness-evidence
	$(PYTHON) scripts/observe.py remove PYTHON=$(PYTHON)
remove: build-correctness-evidence
	$(PYTHON) scripts/control.py down
docker-down:
	$(PYTHON) scripts/control.py docker-down
report: build-resource-evidence build-correctness-evidence
	$(PYTHON) scripts/curate.py

override RESOURCE_SOURCE := resource-evidence
override RESOURCE_BUILD := .build/resource-evidence
override RESOURCE_SOURCE_LINK := ../mysql-flink-clickhouse-airflow/resource-evidence
override RESOURCE_BRIDGE_LINK := ../../mysql-flink-clickhouse-airflow/scripts/resource_report.py
.PHONY: guard-resource-evidence build-resource-evidence check-resource-evidence
guard-resource-evidence:
	@test ! -L scripts && test -f scripts/curate.py && test ! -L scripts/curate.py || { echo 'Expected the local qualification controller' >&2; exit 1; }
	@test "$$(readlink "$(RESOURCE_SOURCE)")" = "$(RESOURCE_SOURCE_LINK)" && test "$$(readlink scripts/resource_report.py)" = "$(RESOURCE_BRIDGE_LINK)" || { echo 'Expected the tracked resource reducer links' >&2; exit 1; }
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

override CORRECTNESS_SOURCE := correctness-evidence
override CORRECTNESS_BUILD := .build/correctness-evidence
.PHONY: guard-correctness-evidence build-correctness-evidence check-offset-evidence check-witness-evidence
guard-correctness-evidence:
	@test ! -L scripts && test -f scripts/correctness_evidence.py && test ! -L scripts/correctness_evidence.py || { echo 'Expected the local CDC verifier' >&2; exit 1; }
	@test -d "$(CORRECTNESS_SOURCE)" && test ! -L "$(CORRECTNESS_SOURCE)" && test ! -L .build && test ! -L "$(CORRECTNESS_BUILD)" || { echo 'Expected unlinked CDC verifier paths' >&2; exit 1; }
	@for directory in "$(CORRECTNESS_SOURCE)" "$(CORRECTNESS_BUILD)"; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo "Refuse linked CDC verifier files in $$directory" >&2; exit 1; }; \
	done
build-correctness-evidence: guard-correctness-evidence
	cmake -S "$(CORRECTNESS_SOURCE)" -B "$(CORRECTNESS_BUILD)" -DCMAKE_BUILD_TYPE=Release
	cmake --build "$(CORRECTNESS_BUILD)" --parallel 1
check-offset-evidence: build-correctness-evidence
	CDC_CHECK_OFFSET_EVIDENCE=1 $(PYTHON) -m unittest discover -s tests -p test_offset_evidence.py
check-witness-evidence: build-correctness-evidence
	CDC_CHECK_WITNESS_EVIDENCE=1 $(PYTHON) -m unittest discover -s tests -p test_witness.py

.PHONY: check-report-admission
check-report-admission: build-resource-evidence build-correctness-evidence
	CDC_CHECK_REPORT_ADMISSION=1 $(PYTHON) -m unittest discover -s tests -p test_report_admission.py -v
