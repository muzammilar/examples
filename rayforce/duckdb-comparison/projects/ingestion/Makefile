# Project entry points; infrastructure belongs to the enclosing lab.
override LAB_DIR := $(abspath $(dir $(lastword $(MAKEFILE_LIST)))/../..)
override PROJECT_DIR := $(abspath $(dir $(lastword $(MAKEFILE_LIST))))
.DEFAULT_GOAL := help
.NOTPARALLEL:
.PHONY: help docker-up up test down docker-down check-controls
help:
	@echo "Ingestion comparison: make docker-up up test down docker-down (separate invocations)"
docker-up:
	$(MAKE) -C "$(LAB_DIR)" docker-up
up:
	$(MAKE) -C "$(LAB_DIR)" up
test:
	$(MAKE) -C "$(LAB_DIR)" test-ingestion
down:
	$(MAKE) -C "$(LAB_DIR)" down
docker-down:
	$(MAKE) -C "$(LAB_DIR)" docker-down
check-controls: check-report-json
	$(MAKE) -C "$(LAB_DIR)" check-controls

CMAKE ?= cmake
override REPORT_BUILD := .build/ingestion-report
BENCHMARK_RUN ?=
CORRECTNESS_RUN ?=
REPORT_OWNER ?= $(LAB_DIR)
export BENCHMARK_RUN CORRECTNESS_RUN REPORT_OWNER
.PHONY: guard-report-json build-report-json check-report-json report-json
guard-report-json:
	@test "$$(pwd -P)" = "$$(cd "$(PROJECT_DIR)" && pwd -P)" || { echo 'Run the ingestion Makefile from its project directory' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(REPORT_BUILD)" && test ! -L ingestion-report || { echo 'Refuse linked ingestion build/source paths' >&2; exit 1; }
	@for directory in ingestion-report "$(REPORT_BUILD)"; do \
	  if test -d "$$directory"; then links=$$(find "$$directory" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked ingestion report inputs' >&2; exit 1; }; fi; \
	done
build-report-json: guard-report-json
	@mkdir -p "$(REPORT_BUILD)"
	@test "$$(cd "$(REPORT_BUILD)" && pwd -P)" = "$$(pwd -P)/.build/ingestion-report" || { echo 'Report build escaped this project' >&2; exit 1; }
	$(CMAKE) -S ingestion-report -B "$(REPORT_BUILD)" -DCMAKE_BUILD_TYPE=Release
	$(CMAKE) --build "$(REPORT_BUILD)" --parallel 1
check-report-json: build-report-json
	PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s tests -p test_report_json.py
report-json: guard-report-json
	@test -n "$$BENCHMARK_RUN" && test -n "$$CORRECTNESS_RUN" || { echo 'Set BENCHMARK_RUN and CORRECTNESS_RUN to explicit ingestion run IDs' >&2; exit 1; }
	@$(MAKE) --no-print-directory -s build-report-json >&2
	@"$(REPORT_BUILD)/ingestion-report" "$$REPORT_OWNER" "$$BENCHMARK_RUN" "$$CORRECTNESS_RUN"
