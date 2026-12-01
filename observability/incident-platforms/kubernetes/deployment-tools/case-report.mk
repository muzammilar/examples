# Shared tracked source; every platform owns its own ignored build and evidence.
CARGO ?= cargo
override REPORT_MANIFEST := report-tool/Cargo.toml
override REPORT_TARGET := .build/case-report
export CASE
.PHONY: report check-report guard-report-build
check: check-report
guard-report-build:
	@test -L report-tool && test "$$(readlink report-tool)" = ../deployment-tools/case-report || { echo 'Expected the tracked incident report source link' >&2; exit 1; }
	@test "$$(cd report-tool && pwd -P)" = "$$(cd .. && pwd -P)/deployment-tools/case-report" || { echo 'Incident report source escaped the checkout' >&2; exit 1; }
	@links=$$(find ../deployment-tools/case-report -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Incident report source contains a linked path' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(REPORT_TARGET)" || { echo 'Report build paths must be real directories' >&2; exit 1; }
	@if test -d "$(REPORT_TARGET)"; then \
	  links=$$(find "$(REPORT_TARGET)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Report build contains a linked path' >&2; exit 1; }; \
	fi
report: guard-report-build
	@$(CARGO) run --quiet --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)" -- "$$CASE"
check-report: guard-report-build
	$(CARGO) fmt --manifest-path "$(REPORT_MANIFEST)" -- --check
	$(CARGO) test --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)" --all-targets -- -D warnings

.PHONY: build-evidence
build-evidence: guard-report-build
	$(CARGO) build --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
	$(PYTHON) -c 'import sys; from pathlib import Path; sys.path.insert(0, "scripts"); from evidence_check import preflight; preflight(Path.cwd())'
up down kind-down preserve-stop test full failover reconcile: build-evidence
check-report: build-evidence
