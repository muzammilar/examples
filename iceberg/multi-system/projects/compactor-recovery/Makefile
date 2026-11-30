# Project entry points; infrastructure belongs to the enclosing lab.
LAB_DIR := $(abspath $(dir $(lastword $(MAKEFILE_LIST)))/../..)
.DEFAULT_GOAL := help
.NOTPARALLEL:
.PHONY: help docker-up up test down docker-down check-controls
help:
	@echo "Compactor recovery: make docker-up up test down docker-down (separate invocations)"
docker-up:
	$(MAKE) -C "$(LAB_DIR)" docker-up
up:
	$(MAKE) -C "$(LAB_DIR)" up
test:
	$(MAKE) -C "$(LAB_DIR)" compactor-crash
down:
	$(MAKE) -C "$(LAB_DIR)" down
docker-down:
	$(MAKE) -C "$(LAB_DIR)" docker-down
check-controls:
	$(MAKE) -C "$(LAB_DIR)" recovery-unit-test

CMAKE ?= cmake
PYTHON ?= python3
override EVIDENCE_BUILD := .build/evidence-check
.PHONY: guard-evidence-build build-evidence-check check-evidence-check
guard-evidence-build:
	@test ! -L evidence-check || { echo 'Refuse linked compactor source ancestry'; exit 1; }
	@links=$$(find evidence-check -type l -print -quit) && test -z "$$links" || { echo 'Refuse linked compactor source input'; exit 1; }
	@test ! -L .build && test ! -L "$(EVIDENCE_BUILD)" || { echo 'Refuse linked compactor build ancestry'; exit 1; }
	@if test -d "$(EVIDENCE_BUILD)"; then \
	  links=$$(find "$(EVIDENCE_BUILD)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked compactor build contents'; exit 1; }; \
	fi
build-evidence-check: guard-evidence-build
	$(CMAKE) -S evidence-check -B "$(EVIDENCE_BUILD)"
	$(CMAKE) --build "$(EVIDENCE_BUILD)" --parallel 1
check-evidence-check: build-evidence-check
	$(MAKE) -C "$(LAB_DIR)" build-original-evidence
	LAB_PROFILE=historical LAB_VARIANT= PYTHONDONTWRITEBYTECODE=1 COMPACTOR_NATIVE_TEST=1 PYTHONPATH="$(LAB_DIR)/scripts:$(LAB_DIR)/tests:$(LAB_DIR)/projects/cold-storage-recovery/scripts:$(CURDIR)/scripts:$(CURDIR)/tests" $(PYTHON) -m unittest test_compactor_cleanup test_compactor_control -v
