SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3.13
CARGO ?= cargo
export PLATFORM ?= openobserve
export OPENOBSERVE_SERVICE ?= openobserve-sync
export LAB_UID := $(shell id -u)
export INGRESS_MODE ?= native
export COMPOSE_PROJECT_NAME := $(if $(filter persistent-queue,$(INGRESS_MODE)),obs-incident-platforms-$(PLATFORM)-persistent-queue,obs-incident-platforms)
.NOTPARALLEL:
.PHONY: check bootstrap bootstrap-case driver-control driver-case status
check:
	$(PYTHON) -m unittest discover -s tests -v
	$(PYTHON) scripts/prepare.py
	$(PYTHON) scripts/control.py check
bootstrap: check
	$(PYTHON) scripts/observe.py bootstrap-case PYTHON=$(PYTHON)
bootstrap-case:
	$(PYTHON) scripts/control.py bootstrap
driver-control:
	$(PYTHON) scripts/observe.py driver-case PYTHON=$(PYTHON)
driver-case:
	$(PYTHON) scripts/control.py driver-control
status:
	$(PYTHON) scripts/control.py status

.PHONY: verify-control verify-case
export CASE
verify-control:
	$(PYTHON) scripts/observe.py verify-case PYTHON=$(PYTHON)
verify-case:
	$(PYTHON) scripts/control.py verify-control

.PHONY: full full-case ingress-crash ingress-case
full:
	$(PYTHON) scripts/observe.py full-case PYTHON=$(PYTHON)
full-case:
	$(PYTHON) scripts/control.py full
ingress-crash:
	$(PYTHON) scripts/observe.py ingress-case PYTHON=$(PYTHON)
ingress-case:
	$(PYTHON) scripts/control.py ingress-crash

.PHONY: docker-up up test down docker-down preserve-stop
docker-up: bootstrap
up:
	$(PYTHON) scripts/observe.py setup-case PYTHON=$(PYTHON)
setup-case:
	$(PYTHON) scripts/control.py up
test:
	$(PYTHON) scripts/observe.py test-case PYTHON=$(PYTHON)
test-case:
	$(PYTHON) scripts/control.py test
down:
	$(PYTHON) scripts/observe.py down-case PYTHON=$(PYTHON)
down-case:
	$(PYTHON) scripts/control.py down
docker-down:
	$(PYTHON) scripts/control.py docker-down
preserve-stop:
	$(PYTHON) scripts/control.py preserve-stop
.PHONY: setup-case test-case down-case

.PHONY: test-production
test-production:
	$(MAKE) test
	$(MAKE) full
	$(MAKE) ingress-crash

.PHONY: queries queries-case
queries:
	$(PYTHON) scripts/observe.py queries-case PYTHON=$(PYTHON)
queries-case:
	$(PYTHON) scripts/control.py queries

# Read-only bounded investigation; never republishes the preserved source.
export REQUEST
.PHONY: tempo-routing-probe tempo-routing-case
tempo-routing-probe:
	$(PYTHON) scripts/observe.py tempo-routing-case PYTHON=$(PYTHON)
tempo-routing-case:
	$(PYTHON) scripts/tempo_routing.py

export RESOURCES
override REPORT_MANIFEST := scripts/case-report/Cargo.toml
override REPORT_BUILD := .build/case-report
.PHONY: report check-report guard-report-build
guard-report-build:
	@test ! -L .build && test ! -L "$(REPORT_BUILD)" || { echo 'Report build paths must be real directories' >&2; exit 1; }
	@test ! -L scripts || { echo 'Report scripts must use the local source directory' >&2; exit 1; }
	@for directory in scripts/case-report "$(REPORT_BUILD)"; do \
		if test -d "$$directory"; then \
			links=$$(find "$$directory" -type l -print -quit) || exit 1; \
			test -z "$$links" || { echo 'Report source and build files must be regular' >&2; exit 1; }; \
		fi; \
	done

report: guard-report-build
	@test -n "$$CASE" || { echo 'Set CASE to the retained case ID' >&2; exit 1; }
	$(CARGO) run --quiet --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_BUILD)" -- "$$CASE" "$${RESOURCES:-}" "$(PYTHON)"

check-report: guard-report-build
	$(CARGO) fmt --manifest-path "$(REPORT_MANIFEST)" -- --check
	$(CARGO) test --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_BUILD)"
	$(CARGO) clippy --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_BUILD)" --all-targets -- -D warnings
