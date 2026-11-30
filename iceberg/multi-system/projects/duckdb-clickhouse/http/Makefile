# This route uses the parent multi-system lab infrastructure.
LAB_DIR := $(abspath $(dir $(lastword $(MAKEFILE_LIST)))/../../..)
.DEFAULT_GOAL := help
.NOTPARALLEL:
.PHONY: help docker-up up test down docker-down check-controls
help:
	@echo "http: make docker-up, up, test, down, docker-down (separate commands)"
docker-up:
	$(MAKE) -C "$(LAB_DIR)" LAB_VARIANT=http docker-up
up:
	$(MAKE) -C "$(LAB_DIR)" LAB_VARIANT=http up
test:
	$(MAKE) -C "$(LAB_DIR)" LAB_VARIANT=http duckdb-clickhouse
down:
	$(MAKE) -C "$(LAB_DIR)" LAB_VARIANT=http down
docker-down:
	$(MAKE) -C "$(LAB_DIR)" LAB_VARIANT=http docker-down
check-controls: check-verifier
	$(MAKE) -C "$(LAB_DIR)" LAB_VARIANT=http recovery-unit-test

CMAKE ?= cmake
override VERIFIER_BUILD := .build/http-verifier
.PHONY: guard-verifier-build check-verifier
guard-verifier-build:
	@test ! -L .build && test ! -L "$(VERIFIER_BUILD)" || { echo 'Refuse linked HTTP verifier build paths' >&2; exit 1; }
	@if test -d "$(VERIFIER_BUILD)"; then \
	  links=$$(find "$(VERIFIER_BUILD)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked HTTP verifier build contents' >&2; exit 1; }; \
	fi
check-verifier: guard-verifier-build
	$(CMAKE) -S scripts/http-verifier -B "$(VERIFIER_BUILD)" -DBUILD_TESTING=ON
	$(CMAKE) --build "$(VERIFIER_BUILD)" --parallel 1
	ctest --test-dir "$(VERIFIER_BUILD)" --output-on-failure
