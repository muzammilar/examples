SHELL := /bin/sh
ROWS ?= 1000000
RATE ?= 50
TRIALS ?= 3
ANALYTICS_WARMUP_S ?= 60
ANALYTICS_DURATION_S ?= 300
HTAP_RESULTS_DIR ?=
MUTABLE_RESULTS_DIR ?=
MUTABLE_CASES ?=
MUTABLE_DIAGNOSTIC_DIR ?=
MUTABLE_FAILURES ?=
SQL ?= SELECT version()
BUILD_DIR := .build/controller
CONTROLLER := $(BUILD_DIR)/cedar-controller
export ROWS RATE TRIALS ANALYTICS_WARMUP_S ANALYTICS_DURATION_S
export SQL
.NOTPARALLEL:
.PHONY: controller check-controls docker-up up test graceful crash backup test-production report benchmark-htap report-htap test-mutable test-mutable-recovery test-mutable-benchmark benchmark-mutable report-mutable-benchmark report-mutable-functional status cli down docker-down
controller: ## Build the native C++ controller; no services are started
	@test ! -L .build && { test ! -e .build || test -d .build; } || { echo 'Build parent must be a real example-owned directory'; exit 1; }
	@mkdir -p .build
	@test "$$(cd .build && pwd -P)" = "$$(pwd -P)/.build" && test ! -L $(BUILD_DIR) || { echo 'Build context escaped owned space'; exit 1; }
	cmake -S deployment-controller -B $(BUILD_DIR) -DCMAKE_BUILD_TYPE=Release
	cmake --build $(BUILD_DIR) --parallel 3
check-controls: controller ## Run isolated offline correctness, evidence and report controls
	ctest --test-dir $(BUILD_DIR) --output-on-failure

docker-up up graceful crash backup test-production status cli down docker-down: controller
	$(CONTROLLER) $@
test: check-controls
	$(CONTROLLER) test
report: controller
	$(CONTROLLER) report
benchmark-htap: check-controls
	$(CONTROLLER) benchmark-htap
test-mutable test-mutable-recovery test-mutable-benchmark benchmark-mutable: check-controls
	$(CONTROLLER) $@
report-htap: controller
	@test -n "$(HTAP_RESULTS_DIR)" || { echo 'Set HTAP_RESULTS_DIR=results/htap/<run-id>'; exit 1; }
	$(CONTROLLER) report-htap "$(HTAP_RESULTS_DIR)"
report-mutable-benchmark: controller
	@test -n "$(MUTABLE_RESULTS_DIR)" || { echo 'Set MUTABLE_RESULTS_DIR=results/mutable-benchmark/<run-id>'; exit 1; }
	$(CONTROLLER) report-mutable-benchmark "$(MUTABLE_RESULTS_DIR)"
report-mutable-functional: controller ## Curate four recovery cases and one short diagnostic
	@test "$(words $(MUTABLE_CASES))" -eq 4 && test -n "$(MUTABLE_DIAGNOSTIC_DIR)" || { echo 'Set MUTABLE_CASES to four paths and MUTABLE_DIAGNOSTIC_DIR to one cohort'; exit 1; }
	$(CONTROLLER) report-mutable-functional --cases $(foreach case_path,$(MUTABLE_CASES),"$(case_path)") --diagnostic-cohort "$(MUTABLE_DIAGNOSTIC_DIR)" --failures $(foreach failure_path,$(MUTABLE_FAILURES),"$(failure_path)")
