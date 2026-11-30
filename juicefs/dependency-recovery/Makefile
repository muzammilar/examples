SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3
FILES ?= 128
LIVE_FILES ?= 512
PAYLOAD_BYTES ?= 262144
export FILES LIVE_FILES PAYLOAD_BYTES
.NOTPARALLEL:
.PHONY: prepare check docker-up up test verify backup locks metadata-outage object-store-outage test-production down docker-down report status
prepare:
	$(PYTHON) scripts/prepare.py
check: prepare
	$(PYTHON) -m unittest discover -s tests
	bash -n file-publication/mount.sh
	docker compose --profile tools config --quiet
docker-up: prepare
	$(PYTHON) scripts/observe.py docker-up
up test verify backup locks metadata-outage object-store-outage down docker-down:
	$(PYTHON) scripts/observe.py $@
test-production:
	$(MAKE) locks
	$(MAKE) metadata-outage
	$(MAKE) object-store-outage
	$(MAKE) verify
report: guard-report-build
	$(CARGO) run --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
status:
	docker compose ps --all

CARGO ?= cargo
override REPORT_MANIFEST := scripts/report-curator/Cargo.toml
override REPORT_TARGET := .build/report-curator
.PHONY: guard-report-build check-report
guard-report-build:
	@test ! -L .build && test ! -L "$(REPORT_TARGET)" || { echo 'Report build paths must be real directories' >&2; exit 1; }
	@if test -d "$(REPORT_TARGET)"; then \
	  links=$$(find "$(REPORT_TARGET)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Report build contains a linked path' >&2; exit 1; }; \
	fi
check-report: guard-report-build
	$(CARGO) fmt --manifest-path "$(REPORT_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)" --all-targets -- -D warnings
