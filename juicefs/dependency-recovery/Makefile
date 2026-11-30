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
check: prepare build-report build-resource-observer
	$(PYTHON) -m unittest discover -s tests
	bash -n file-publication/mount.sh
	docker compose --profile tools config --quiet
docker-up: build-resource-observer prepare build-report
	"$(OBSERVER_TARGET)/debug/juicefs-resource-observer" "$(PYTHON)" $@
up test verify backup locks metadata-outage object-store-outage down docker-down: build-resource-observer
	"$(OBSERVER_TARGET)/debug/juicefs-resource-observer" "$(PYTHON)" $@
up test verify backup metadata-outage object-store-outage down docker-down: build-report
test-production:
	$(MAKE) locks
	$(MAKE) metadata-outage
	$(MAKE) object-store-outage
	$(MAKE) verify
report: guard-report-build
	$(CARGO) run --locked --release --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
status:
	docker compose ps --all

CARGO ?= cargo
override OBSERVER_MANIFEST := scripts/resource-observer/Cargo.toml
override OBSERVER_TARGET := .build/resource-observer
.PHONY: guard-observer-build build-resource-observer check-resource-observer
guard-observer-build:
	@test ! -L scripts && test ! -L scripts/resource-observer && test ! -L .build && test ! -L "$(OBSERVER_TARGET)" || { echo 'Observer source and build paths must be local directories' >&2; exit 1; }
	@for directory in scripts/resource-observer "$(OBSERVER_TARGET)"; do \
	  if test -d "$$directory"; then \
	    links=$$(find "$$directory" -type l -print -quit) || exit 1; \
	    test -z "$$links" || { echo 'Observer source and build files must be regular' >&2; exit 1; }; \
	  fi; \
	done
build-resource-observer: guard-observer-build
	$(CARGO) build --locked --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_TARGET)"
check-resource-observer: build-resource-observer
	$(CARGO) fmt --manifest-path "$(OBSERVER_MANIFEST)" -- --check
	$(CARGO) clippy --locked --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_TARGET)" -- -D warnings
	$(PYTHON) -m unittest discover -s tests -p test_resource_observer.py

override REPORT_MANIFEST := scripts/report-curator/Cargo.toml
override REPORT_TARGET := .build/report-curator
.PHONY: guard-report-build build-report check-report
guard-report-build:
	@test ! -L scripts && test ! -L scripts/report-curator && test ! -L .build && test ! -L "$(REPORT_TARGET)" || { echo 'Report source and build paths must be real directories' >&2; exit 1; }
	@for directory in scripts/report-curator "$(REPORT_TARGET)"; do \
	  if test -d "$$directory"; then \
	    links=$$(find "$$directory" -type l -print -quit) || exit 1; \
	    test -z "$$links" || { echo 'Report source and build files must be regular' >&2; exit 1; }; \
	  fi; \
	done
build-report: guard-report-build
	$(CARGO) build --locked --release --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
check-report: build-report
	$(CARGO) fmt --manifest-path "$(REPORT_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)" --all-targets -- -D warnings
	$(PYTHON) -m unittest discover -s tests -p test_audit.py
	$(PYTHON) -m unittest discover -s tests -p test_readiness.py
