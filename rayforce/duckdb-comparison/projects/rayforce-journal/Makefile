# Project entry points; infrastructure belongs to the enclosing lab.
LAB_DIR := $(abspath $(dir $(lastword $(MAKEFILE_LIST)))/../..)
.DEFAULT_GOAL := help
.NOTPARALLEL:
.PHONY: help docker-up up test down docker-down check-controls
help:
	@echo "Rayforce journal recovery: make docker-up up test down docker-down (separate invocations)"
docker-up:
	$(MAKE) -C "$(LAB_DIR)" docker-up
up:
	$(MAKE) -C "$(LAB_DIR)" up
test:
	$(MAKE) -C "$(LAB_DIR)" test-journal-recovery
down:
	$(MAKE) -C "$(LAB_DIR)" down
docker-down:
	$(MAKE) -C "$(LAB_DIR)" docker-down
check-controls:
	$(MAKE) -C "$(LAB_DIR)" check-controls

CMAKE ?= cmake
PYTHON ?= python3
override REPORT_BUILD := .build/journal-report
export JOURNAL_RESULT JOURNAL_REPORT_OUTPUT
.PHONY: guard-journal-report build-journal-report check-journal-report report-native
guard-journal-report:
	@test ! -L .build && test ! -L "$(REPORT_BUILD)" || { echo 'Refuse linked journal report build ancestry'; exit 1; }
	@links=$$(find journal-report -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked journal report source'; exit 1; }
	@if test -d "$(REPORT_BUILD)"; then \
	  links=$$(find "$(REPORT_BUILD)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked journal report build contents'; exit 1; }; \
	fi
build-journal-report: guard-journal-report
	$(CMAKE) -S journal-report -B "$(REPORT_BUILD)"
	$(CMAKE) --build "$(REPORT_BUILD)" --parallel 1
check-journal-report: build-journal-report
	PYTHONDONTWRITEBYTECODE=1 $(PYTHON) -m unittest discover -s tests -p test_journal_report.py -v
report-native: build-journal-report
	@test -n "$$JOURNAL_RESULT" || { echo 'Set JOURNAL_RESULT to an explicit journal-live case'; exit 1; }
	@set -- "$$JOURNAL_RESULT"; \
	  if test -n "$$JOURNAL_REPORT_OUTPUT"; then set -- "$$@" --output "$$JOURNAL_REPORT_OUTPUT"; fi; \
	  cd "$(LAB_DIR)" && $(PYTHON) "$(CURDIR)/scripts/write_journal_results.py" "$$@"
