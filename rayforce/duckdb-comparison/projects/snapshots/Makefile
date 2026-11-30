# Project entry points; infrastructure belongs to the enclosing lab.
override LAB_DIR := $(abspath $(dir $(lastword $(MAKEFILE_LIST)))/../..)
.DEFAULT_GOAL := help
.NOTPARALLEL:
.PHONY: help docker-up up test down docker-down check-controls
help:
	@echo "Persisted snapshots: make docker-up up test down docker-down (separate invocations)"
docker-up:
	$(MAKE) -C "$(LAB_DIR)" docker-up
up:
	$(MAKE) -C "$(LAB_DIR)" up
test:
	$(MAKE) -C "$(LAB_DIR)" test-persistence-capability
down:
	$(MAKE) -C "$(LAB_DIR)" down
docker-down:
	$(MAKE) -C "$(LAB_DIR)" docker-down
check-controls:
	$(MAKE) -C "$(LAB_DIR)" check-controls

CMAKE ?= cmake
override REPORT_BUILD := .build/persistence-report
RAY_RESULT ?=
DUCK_RESULT ?=
export RAY_RESULT DUCK_RESULT
.PHONY: guard-native-report-path native-report-build check-native-report report-native
guard-native-report-path:
	@test ! -L .build && test ! -L "$(REPORT_BUILD)" && test ! -L persistence-report || { echo 'Refuse a symlinked report build path'; exit 1; }
	@for directory in persistence-report "$(REPORT_BUILD)"; do \
	  if test -d "$$directory"; then links=$$(find "$$directory" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked snapshot report inputs'; exit 1; }; fi; \
	done
native-report-build: guard-native-report-path
	@mkdir -p "$(REPORT_BUILD)"
	@test "$$(cd "$(REPORT_BUILD)" && pwd -P)" = "$$(pwd -P)/.build/persistence-report" || { echo 'Report build path escaped the project'; exit 1; }
	$(CMAKE) -S persistence-report -B "$(REPORT_BUILD)" -DBUILD_TESTING=ON
	$(CMAKE) --build "$(REPORT_BUILD)" --parallel 1
check-native-report: native-report-build
	ctest --test-dir "$(REPORT_BUILD)" --output-on-failure
report-native: guard-native-report-path
	@test -n "$$RAY_RESULT" && test -n "$$DUCK_RESULT" || { echo 'Set RAY_RESULT and DUCK_RESULT to explicit result.json paths'; exit 1; }
	@$(MAKE) --no-print-directory -s native-report-build >&2
	@"$(REPORT_BUILD)/snapshot-report" "$(LAB_DIR)" "$$RAY_RESULT" "$$DUCK_RESULT"
