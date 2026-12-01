# Project entry points; infrastructure belongs to the enclosing lab.
LAB_DIR := $(abspath $(dir $(lastword $(MAKEFILE_LIST)))/../..)
.DEFAULT_GOAL := help
.NOTPARALLEL:
.PHONY: help docker-up up test down docker-down check-controls
help:
	@echo "Cold storage recovery: make docker-up up test down docker-down (separate invocations)"
docker-up:
	$(MAKE) -C "$(LAB_DIR)" docker-up
up:
	$(MAKE) -C "$(LAB_DIR)" up
test:
	$(MAKE) -C "$(LAB_DIR)" cold-storage
down:
	$(MAKE) -C "$(LAB_DIR)" down
docker-down:
	$(MAKE) -C "$(LAB_DIR)" docker-down
check-controls:
	$(MAKE) -C "$(LAB_DIR)" recovery-unit-test

CMAKE ?= cmake
PYTHON ?= python3
override ORIGINAL_BUILD := .build/original-evidence
export CASE
.PHONY: guard-original-build build-original-evidence check-original-evidence replay-original-evidence replay-prefault-evidence replay-retirement-readonly
guard-original-build:
	@test ! -L .build && test ! -L "$(ORIGINAL_BUILD)" || { echo 'Refuse linked original-evidence build ancestry'; exit 1; }
	@if test -d "$(ORIGINAL_BUILD)"; then \
	  links=$$(find "$(ORIGINAL_BUILD)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked original-evidence build contents'; exit 1; }; \
	fi
build-original-evidence: guard-original-build
	@$(CMAKE) -S original-evidence -B "$(ORIGINAL_BUILD)" -DBUILD_TESTING=ON >&2
	@$(CMAKE) --build "$(ORIGINAL_BUILD)" --parallel 1 >&2
check-original-evidence: build-original-evidence
	ctest --test-dir "$(ORIGINAL_BUILD)" --output-on-failure
	LAB_PROFILE=historical LAB_VARIANT= PREFAULT_NATIVE_TEST=1 PYTHONDONTWRITEBYTECODE=1 PYTHONPATH="$(LAB_DIR)/scripts:$(LAB_DIR)/tests:$(CURDIR)/scripts:$(CURDIR)/tests" $(PYTHON) -m unittest test_prefault_archive test_compound_archive test_failed_preservation test_cold_cleanup test_recovery_retirement test_retirement_readonly -v
replay-original-evidence: build-original-evidence
	@test -n "$$CASE" || { echo 'Set CASE to the retained compound failure'; exit 1; }
	@LAB_PROFILE=historical LAB_VARIANT= PYTHONDONTWRITEBYTECODE=1 PYTHONPATH="$(LAB_DIR)/scripts:$(CURDIR)/scripts" $(PYTHON) -c 'import json, os; import compound_archive; print(json.dumps(compound_archive.original_evidence(os.environ["CASE"]), indent=2))'
replay-prefault-evidence: build-original-evidence
	@test -n "$$CASE" || { echo 'Set CASE to the retained pre-fault failure'; exit 1; }
	@LAB_PROFILE=historical LAB_VARIANT= PYTHONDONTWRITEBYTECODE=1 PYTHONPATH="$(LAB_DIR)/scripts:$(CURDIR)/scripts" $(PYTHON) -c 'import json, os; from pathlib import Path; import prefault_archive; receipt, path, artifacts = prefault_archive.archived_base(Path(os.environ["CASE"]).resolve()); print(json.dumps({"receipt": receipt, "receipt_path": str(path), "artifacts": artifacts}, indent=2))'

# Read-only replay of the identified failed-but-archived retirement.
replay-retirement-readonly: build-original-evidence
	@test -n "$$CASE" || { echo 'Set CASE to the retained precision-failure case'; exit 1; }
	@LAB_PROFILE=historical LAB_VARIANT= PYTHONDONTWRITEBYTECODE=1 PYTHONPATH="$(LAB_DIR)/scripts:$(CURDIR)/scripts" $(PYTHON) -c 'import json, os; import cold_cleanup, recovery_retirement; receipt, path, artifacts = recovery_retirement.archived_base(cold_cleanup.owned(os.environ["CASE"])); print(json.dumps({"receipt": receipt, "receipt_path": str(path), "artifacts": artifacts}, indent=2))'
