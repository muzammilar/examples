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
	"$(OBSERVER_BUILD)/debug/incident-resource-observer" bootstrap-case PYTHON=$(PYTHON)
bootstrap-case:
	$(PYTHON) scripts/control.py bootstrap
driver-control:
	"$(OBSERVER_BUILD)/debug/incident-resource-observer" driver-case PYTHON=$(PYTHON)
driver-case:
	$(PYTHON) scripts/control.py driver-control
status:
	$(PYTHON) scripts/control.py status

.PHONY: verify-control verify-case
export CASE
verify-control:
	"$(OBSERVER_BUILD)/debug/incident-resource-observer" verify-case PYTHON=$(PYTHON)
verify-case:
	$(PYTHON) scripts/control.py verify-control

.PHONY: full full-case ingress-crash ingress-case
full:
	"$(OBSERVER_BUILD)/debug/incident-resource-observer" full-case PYTHON=$(PYTHON)
full-case:
	$(PYTHON) scripts/control.py full
ingress-crash:
	"$(OBSERVER_BUILD)/debug/incident-resource-observer" ingress-case PYTHON=$(PYTHON)
ingress-case:
	$(PYTHON) scripts/control.py ingress-crash

.PHONY: docker-up up test down docker-down preserve-stop
docker-up: bootstrap
up:
	"$(OBSERVER_BUILD)/debug/incident-resource-observer" setup-case PYTHON=$(PYTHON)
setup-case:
	$(PYTHON) scripts/control.py up
test:
	"$(OBSERVER_BUILD)/debug/incident-resource-observer" test-case PYTHON=$(PYTHON)
test-case:
	$(PYTHON) scripts/control.py test
down:
	"$(OBSERVER_BUILD)/debug/incident-resource-observer" down-case PYTHON=$(PYTHON)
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
	"$(OBSERVER_BUILD)/debug/incident-resource-observer" queries-case PYTHON=$(PYTHON)
queries-case:
	$(PYTHON) scripts/control.py queries

# Read-only bounded investigation; never republishes the preserved source.
export REQUEST
.PHONY: tempo-routing-probe tempo-routing-case
tempo-routing-probe: build-grafana-bootstrap
	"$(OBSERVER_BUILD)/debug/incident-resource-observer" tempo-routing-case PYTHON=$(PYTHON)
tempo-routing-case: build-grafana-bootstrap
	$(PYTHON) scripts/tempo_routing.py

override RESOURCE_FILTER_DEFINED := $(if $(filter undefined,$(origin PHASE_PREFIX)),no,yes)
export RESOURCES WINDOW PHASE_PREFIX
override REPORT_MANIFEST := scripts/case-report/Cargo.toml
override REPORT_BUILD := .build/case-report
override RESOURCE_MANIFEST := scripts/resource-reducer/Cargo.toml
override RESOURCE_BUILD := .build/resource-reducer
.PHONY: report check-report resource-report check-resource-reducer guard-report-build build-case-report
check driver-control verify-control full ingress-crash up test down: build-case-report
driver-case verify-case setup-case test-case down-case full-case ingress-case queries queries-case docker-down preserve-stop: build-case-report
guard-report-build:
	@test ! -L .build && test ! -L "$(REPORT_BUILD)" && test ! -L "$(RESOURCE_BUILD)" || { echo 'Report build paths must be real directories' >&2; exit 1; }
	@test ! -L scripts || { echo 'Report scripts must use the local source directory' >&2; exit 1; }
	@for directory in scripts/case-report scripts/resource-reducer "$(REPORT_BUILD)" "$(RESOURCE_BUILD)"; do \
		if test -d "$$directory"; then \
			links=$$(find "$$directory" -type l -print -quit) || exit 1; \
			test -z "$$links" || { echo 'Report source and build files must be regular' >&2; exit 1; }; \
		fi; \
	done

report: guard-report-build
	@test -n "$$CASE" || { echo 'Set CASE to the retained case ID' >&2; exit 1; }
	$(CARGO) run --quiet --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_BUILD)" -- "$$CASE" "$${RESOURCES:-}"

build-case-report: guard-report-build
	$(CARGO) build --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_BUILD)"

check-report: guard-report-build
	$(CARGO) fmt --manifest-path "$(REPORT_MANIFEST)" -- --check
	$(CARGO) test --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_BUILD)"
	$(CARGO) clippy --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_BUILD)" --all-targets -- -D warnings

resource-report: guard-report-build
	@test -n "$${WINDOW:-}" || { echo 'Set WINDOW to a retained Docker resource journal' >&2; exit 1; }
	@set -- "$$WINDOW"; if test "$(RESOURCE_FILTER_DEFINED)" = yes; then set -- "$$@" "$$PHASE_PREFIX"; fi; \
	$(CARGO) run --quiet --locked --jobs 1 --manifest-path "$(RESOURCE_MANIFEST)" --target-dir "$(RESOURCE_BUILD)" -- "$$@"

check-resource-reducer: guard-report-build
	$(CARGO) fmt --manifest-path "$(RESOURCE_MANIFEST)" -- --check
	$(CARGO) test --locked --jobs 1 --manifest-path "$(RESOURCE_MANIFEST)" --target-dir "$(RESOURCE_BUILD)"
	$(CARGO) clippy --locked --jobs 1 --manifest-path "$(RESOURCE_MANIFEST)" --target-dir "$(RESOURCE_BUILD)" --all-targets -- -D warnings

# Native platform startup is separate from the read-only case publisher.
override PLATFORM_BOOTSTRAP_MANIFEST := scripts/platform-bootstrap/Cargo.toml
override PLATFORM_BOOTSTRAP_BUILD := .build/platform-bootstrap
.PHONY: guard-platform-bootstrap build-platform-bootstrap check-platform-bootstrap build-grafana-bootstrap check-grafana-bootstrap build-clickstack-bootstrap check-clickstack-bootstrap
guard-platform-bootstrap:
	@test ! -L scripts && test ! -L scripts/platform-bootstrap && test ! -L .build && test ! -L "$(PLATFORM_BOOTSTRAP_BUILD)" || { echo 'Refuse linked platform bootstrap ancestry' >&2; exit 1; }
	@for directory in scripts/platform-bootstrap "$(PLATFORM_BOOTSTRAP_BUILD)"; do \
	  if test -d "$$directory"; then \
	    links=$$(find "$$directory" -type l -print -quit) || exit 1; \
	    test -z "$$links" || { echo 'Refuse linked platform bootstrap source/build contents' >&2; exit 1; }; \
	  fi; \
	done
build-platform-bootstrap: guard-platform-bootstrap
	$(CARGO) build --locked --jobs 1 --manifest-path "$(PLATFORM_BOOTSTRAP_MANIFEST)" --target-dir "$(PLATFORM_BOOTSTRAP_BUILD)"
build-grafana-bootstrap build-clickstack-bootstrap: build-platform-bootstrap
check-platform-bootstrap: build-platform-bootstrap
	$(CARGO) fmt --manifest-path "$(PLATFORM_BOOTSTRAP_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(PLATFORM_BOOTSTRAP_MANIFEST)" --target-dir "$(PLATFORM_BOOTSTRAP_BUILD)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(PLATFORM_BOOTSTRAP_MANIFEST)" --target-dir "$(PLATFORM_BOOTSTRAP_BUILD)" --all-targets -- -D warnings
check-grafana-bootstrap: check-platform-bootstrap
	GRAFANA_BOOTSTRAP_TEST_REQUIRED=1 PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=scripts:tests $(PYTHON) -m unittest -v test_grafana_bootstrap
ifeq ($(PLATFORM),grafana)
check: check-grafana-bootstrap
bootstrap-case driver-control driver-case up setup-case test test-case verify-control verify-case full full-case ingress-crash ingress-case: build-platform-bootstrap
endif

check-clickstack-bootstrap: check-platform-bootstrap
	CLICKSTACK_BOOTSTRAP_TEST_REQUIRED=1 PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=scripts:tests $(PYTHON) -m unittest -v test_clickstack_bootstrap
ifeq ($(PLATFORM),clickstack)
check: check-clickstack-bootstrap
bootstrap-case: build-platform-bootstrap
endif

.PHONY: check-lifecycle-custody
check-lifecycle-custody: build-case-report
	PYTHONPATH=scripts $(PYTHON) -m unittest discover -s tests -p test_lifecycle.py -v

.PHONY: build-signoz-bootstrap check-signoz-bootstrap
build-signoz-bootstrap: build-platform-bootstrap
check-signoz-bootstrap: check-platform-bootstrap
	SIGNOZ_BOOTSTRAP_TEST_REQUIRED=1 PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=scripts:tests $(PYTHON) -m unittest -v test_signoz_bootstrap
ifeq ($(PLATFORM),signoz)
check: check-signoz-bootstrap
bootstrap-case: build-platform-bootstrap
endif

# Whole resource observation transport and observed-child lifecycle are native.
override OBSERVER_MANIFEST := scripts/resource-observer/Cargo.toml
override OBSERVER_BUILD := .build/resource-observer
.PHONY: guard-resource-observer build-resource-observer check-resource-observer
guard-resource-observer:
	@test ! -L scripts && test ! -L scripts/resource-observer && test ! -L .build && test ! -L "$(OBSERVER_BUILD)" || { echo 'Refuse linked resource observer ancestry' >&2; exit 1; }
	@for directory in scripts/resource-observer "$(OBSERVER_BUILD)"; do \
	  if test -d "$$directory"; then \
	    links=$$(find "$$directory" -type l -print -quit) || exit 1; \
	    test -z "$$links" || { echo 'Refuse linked resource observer source/build contents' >&2; exit 1; }; \
	  fi; \
	done
build-resource-observer: guard-resource-observer
	$(CARGO) build --locked --offline --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_BUILD)"
check-resource-observer: guard-resource-observer
	$(CARGO) fmt --manifest-path "$(OBSERVER_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_BUILD)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_BUILD)" --all-targets -- -D warnings
	$(PYTHON) -m unittest discover -s tests -p test_observer_endpoint.py -v
bootstrap driver-control verify-control full ingress-crash up test down queries tempo-routing-probe: build-resource-observer

check: check-resource-observer
