SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3
COMPOSE := docker compose --project-name mysql-flink-clickhouse-airflow
export COMPOSE_PROJECT_NAME := mysql-flink-clickhouse-airflow
export LAB_UID := $(shell id -u)
ORDER_COUNT ?= 1000000
CUSTOMER_COUNT ?= 10000
export ORDER_COUNT CUSTOMER_COUNT
.NOTPARALLEL:
.PHONY: check docker-up infrastructure up initialize test test-production production-cases verify status cli down remove docker-down report connector-lifecycle connector-case backfill-recovery backfill-case worker-recovery worker-case

check: ## Compile actors and validate native deployment files.
	$(PYTHON) -m unittest discover -s tests
	$(COMPOSE) config --quiet
	$(COMPOSE) build orders-workload jobmanager airflow-api
docker-up: check ## Prepare the isolated local infrastructure.
	$(PYTHON) scripts/observe.py infrastructure PYTHON=$(PYTHON)
infrastructure:
	$(PYTHON) scripts/control.py docker-up
up: ## Seed and verify source input, register CDC and submit the join.
	$(PYTHON) scripts/observe.py initialize PYTHON=$(PYTHON)
initialize:
	$(PYTHON) scripts/control.py up
.PHONY: resume-submission resume-sql
resume-submission: ## Resume failed SQL submission over acknowledged seed data.
	$(PYTHON) scripts/observe.py resume-sql PYTHON=$(PYTHON)
resume-sql:
	$(PYTHON) scripts/control.py resume-submission
test: test-production ## Run the focused serial correctness/recovery cases.
test-production:
	$(PYTHON) scripts/observe.py production-cases PYTHON=$(PYTHON)
production-cases:
	$(PYTHON) scripts/control.py test
connector-lifecycle: ## Pause/resume Connect under live source writes and reads.
	$(PYTHON) scripts/observe.py connector-case PYTHON=$(PYTHON)
connector-case:
	$(PYTHON) scripts/control.py connector-lifecycle
backfill-recovery: ## Recover an interrupted incremental snapshot after additive DDL.
	$(PYTHON) scripts/observe.py backfill-case PYTHON=$(PYTHON)
backfill-case:
	$(PYTHON) scripts/control.py backfill-recovery
worker-recovery: ## Crash one TaskManager and verify checkpoint recovery.
	$(PYTHON) scripts/observe.py worker-case PYTHON=$(PYTHON)
worker-case:
	$(PYTHON) scripts/control.py worker-recovery
verify: ## Reconcile existing acknowledged data; never reset it.
	$(PYTHON) scripts/observe.py verify-retained PYTHON=$(PYTHON)
.PHONY: verify-retained
verify-retained:
	$(PYTHON) scripts/control.py verify
status: ## Show this example's roles only.
	$(COMPOSE) ps --all
cli:
	$(COMPOSE) exec ch1 clickhouse-client --user lab --password local-control-only
down: ## Verify preserved history and remove application state.
	$(PYTHON) scripts/observe.py remove PYTHON=$(PYTHON)
remove:
	$(PYTHON) scripts/control.py down
docker-down: ## Destroy verified example-owned infrastructure.
	$(PYTHON) scripts/control.py docker-down
report: build-report-evidence build-resource-evidence
	$(PYTHON) scripts/curate.py

.PHONY: guard-report-evidence build-report-evidence check-report-evidence guard-resource-evidence build-resource-evidence check-resource-evidence
guard-report-evidence guard-resource-evidence:
	@test ! -L .build || { echo 'Refuse linked report build state' >&2; exit 1; }
	@for directory in "$(@:guard-%=%)" ".build/$(@:guard-%=%)"; do \
	  test ! -L "$$directory" && { test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; }; } || { echo "Refuse linked report checker contents in $$directory" >&2; exit 1; }; \
	done
build-report-evidence build-resource-evidence: build-%: guard-%
	cmake -S "$*" -B ".build/$*" -DCMAKE_BUILD_TYPE=Release
	cmake --build ".build/$*" --parallel 1
check-report-evidence: build-report-evidence
	CDC_CHECK_REPORT_EVIDENCE=1 $(PYTHON) -m unittest discover -s tests -p test_report_evidence.py
check-resource-evidence: build-resource-evidence
	CDC_CHECK_RESOURCE_EVIDENCE=1 $(PYTHON) -m unittest discover -s tests -p test_resource_report_evidence.py

# Source-pin the host oracle before observers or correctness-sensitive actions.
test test-production production-cases connector-lifecycle connector-case backfill-recovery backfill-case worker-recovery worker-case verify verify-retained down remove: build-report-evidence
.PHONY: check-correctness-evidence
check-correctness-evidence: build-report-evidence
	CDC_CHECK_CORRECTNESS_EVIDENCE=1 $(PYTHON) -m unittest discover -s tests -p test_correctness_evidence.py

.PHONY: guard-correctness-entrypoints
guard-report-evidence: guard-correctness-entrypoints
guard-correctness-entrypoints:
	@test -d scripts && test ! -L scripts || { echo 'Refuse linked correctness scripts ancestry' >&2; exit 1; }
	@for script in control.py correctness.py correctness_evidence.py curate.py lab.py; do \
	  test -f "scripts/$$script" && test ! -L "scripts/$$script" || { echo 'Expected regular correctness entrypoints' >&2; exit 1; }; \
	done
