# This route uses the parent multi-system lab infrastructure.
LAB_DIR := $(abspath $(dir $(lastword $(MAKEFILE_LIST)))/../../..)
.DEFAULT_GOAL := help
.NOTPARALLEL:
.PHONY: help docker-up up test down docker-down check-controls
help:
	@echo "clickhouse-scanner: make docker-up, up, test, down, docker-down (separate commands)"
docker-up:
	$(MAKE) -C "$(LAB_DIR)" LAB_VARIANT= docker-up
up:
	$(MAKE) -C "$(LAB_DIR)" LAB_VARIANT= up
test:
	$(MAKE) -C "$(LAB_DIR)" LAB_VARIANT= duckdb-clickhouse-native
down:
	$(MAKE) -C "$(LAB_DIR)" LAB_VARIANT= down
docker-down:
	$(MAKE) -C "$(LAB_DIR)" LAB_VARIANT= docker-down
check-controls:
	$(MAKE) -C "$(LAB_DIR)" LAB_VARIANT= recovery-unit-test
.PHONY: read-repro read-isolation
read-repro:
	$(MAKE) -C "$(LAB_DIR)" LAB_VARIANT= duckdb-clickhouse-read-repro
read-isolation:
	$(MAKE) -C "$(LAB_DIR)" LAB_VARIANT= connector-read-isolation

CMAKE ?= cmake
override WITNESS_BUILD := .build/witness-report
.PHONY: build-witness-report
build-witness-report:
	@test ! -L scripts && test ! -L scripts/witness-report || { echo 'Refuse a symlinked witness source path'; exit 1; }
	@test ! -L .build && test ! -L "$(WITNESS_BUILD)" || { echo 'Refuse a symlinked witness build path'; exit 1; }
	@links=$$(find scripts/witness-report -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Witness source contains a linked path'; exit 1; }
	@if [ -d "$(WITNESS_BUILD)" ]; then \
	  links=$$(find "$(WITNESS_BUILD)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Witness build contains a linked path'; exit 1; }; \
	fi
	$(CMAKE) -S scripts/witness-report -B "$(WITNESS_BUILD)"
	$(CMAKE) --build "$(WITNESS_BUILD)" --parallel 1
