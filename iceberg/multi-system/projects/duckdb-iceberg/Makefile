# Project entry points; infrastructure belongs to the enclosing lab.
LAB_DIR := $(abspath $(dir $(lastword $(MAKEFILE_LIST)))/../..)
.DEFAULT_GOAL := help
.NOTPARALLEL:
.PHONY: help docker-up up test down docker-down check-controls
help:
	@echo "DuckDB Iceberg maintenance: make docker-up up test down docker-down (separate invocations)"
docker-up:
	$(MAKE) -C "$(LAB_DIR)" docker-up
up:
	$(MAKE) -C "$(LAB_DIR)" up
test:
	$(MAKE) -C "$(LAB_DIR)" duckdb-maintenance
down:
	$(MAKE) -C "$(LAB_DIR)" down
docker-down:
	$(MAKE) -C "$(LAB_DIR)" docker-down
check-controls:
	$(MAKE) -C "$(LAB_DIR)" recovery-unit-test

# The body oracle reads evidence only; no Docker or database dependency.
CMAKE ?= cmake
PYTHON ?= python3
.PHONY: guard-body-oracle-build build-body-oracle check-body-oracle
guard-body-oracle-build:
	@test ! -L .build && test ! -L .build/body-oracle && test ! -L body-oracle || { echo 'Refuse linked body-oracle build ancestry'; exit 1; }
	@for directory in body-oracle .build/body-oracle; do \
	  if test -d "$$directory"; then links=$$(find "$$directory" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked body-oracle inputs'; exit 1; }; fi; \
	done
build-body-oracle: guard-body-oracle-build
	$(CMAKE) -S body-oracle -B .build/body-oracle -DCMAKE_BUILD_TYPE=Release
	$(CMAKE) --build .build/body-oracle --parallel 1
check-body-oracle: build-body-oracle
	PYTHONPATH=scripts $(PYTHON) -m unittest discover -s tests -p test_body_oracle.py -v
