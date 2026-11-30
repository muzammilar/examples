SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3
COMPOSE := docker compose --project-name seaweedfs-filesystem-cluster
export COMPOSE_PROJECT_NAME := seaweedfs-filesystem-cluster
FILES ?= 128
PAYLOAD_BYTES ?= 262144
COMPARE_FILES ?= 256
NATIVE_HTTP ?= 0
export COMPARE_FILES
export FILES PAYLOAD_BYTES
.NOTPARALLEL:
.PHONY: build docker-up up test verify status down docker-down
build:
	$(COMPOSE) build files-writer
docker-up: build
	$(PYTHON) scripts/control.py docker-up
up: build-qualification-report build
	$(PYTHON) scripts/control.py up
	@if [ "$(NATIVE_HTTP)" = 1 ]; then $(MAKE) api-up; fi
test: build-qualification-report
	$(PYTHON) scripts/control.py test
	@if [ "$(NATIVE_HTTP)" = 1 ]; then $(MAKE) api-test; fi
verify: build-qualification-report
	$(PYTHON) scripts/control.py verify
status:
	$(COMPOSE) ps
down: build-qualification-report
	$(PYTHON) scripts/control.py down
docker-down:
	$(PYTHON) scripts/control.py docker-down

.PHONY: locks filer-failure test-production
locks: build-qualification-report
	$(PYTHON) scripts/production.py locks
filer-failure: build-qualification-report
	$(PYTHON) scripts/production.py filer-failure
test-production:
	$(MAKE) verify
	$(MAKE) locks
	$(MAKE) filer-failure
	$(MAKE) verify

.PHONY: resources
resources:
	$(PYTHON) scripts/storage_resources.py

.PHONY: cli
cli:
	$(COMPOSE) exec master0 weed shell -master=master0:9333

.PHONY: unit-test
unit-test: build-qualification-report
	$(PYTHON) -m unittest discover -s tests -v

.PHONY: api-up api-test api-verify
api-up:
	$(PYTHON) projects/native-http/http_project.py up
api-test: build-qualification-report
	$(PYTHON) projects/native-http/http_project.py test
api-verify:
	$(PYTHON) projects/native-http/http_project.py verify

.PHONY: api-compare
api-compare: build-qualification-report
	$(PYTHON) projects/native-http/compare.py

.PHONY: api-filer-failure api-test-production
api-filer-failure: build-qualification-report
	$(PYTHON) projects/native-http/filer_failure.py
api-test-production:
	$(MAKE) api-verify
	$(MAKE) api-filer-failure
	$(MAKE) api-verify

.PHONY: publication-stalls
publication-stalls: build-qualification-report
	$(PYTHON) projects/fuse-publication-stalls/diagnose.py

# Qualification and journal proof read local inputs only.
CMAKE ?= cmake
override QUALIFICATION_BUILD := .build/qualification-report
QUALIFICATION_CASE ?=
QUALIFICATION_RESOURCES ?=
QUALIFICATION_NATIVE ?=
QUALIFICATION_LOCKS ?=
QUALIFICATION_OUTPUT ?=
export QUALIFICATION_RESOURCES
.PHONY: guard-qualification-build build-qualification-report check-qualification-report report-qualification resource-report
guard-qualification-build:
	@test ! -L .build && test ! -L "$(QUALIFICATION_BUILD)" || { echo 'Refuse linked qualification build ancestry'; exit 1; }
	@test ! -L scripts && test ! -L scripts/qualification-report || { echo 'Refuse linked qualification source ancestry'; exit 1; }
	@for name in CMakeLists.txt main.cpp report.cpp native_http.cpp report.hpp tests.cpp; do \
	  test ! -L "scripts/qualification-report/$$name" || { echo 'Refuse linked qualification source'; exit 1; }; \
	done
	@test -L scripts/qualification-report/docker-counter-source && \
	  test "$$(readlink scripts/qualification-report/docker-counter-source)" = ../../../../ceph/filesystem-ha/scripts/recovery-report && \
	  test "$$(cd scripts/qualification-report/docker-counter-source && pwd -P)" = "$$(cd ../.. && pwd -P)/ceph/filesystem-ha/scripts/recovery-report" || \
	  { echo 'Expected tracked Docker counter source'; exit 1; }
	@links=$$(find -H scripts/qualification-report/docker-counter-source -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked Docker counter input files'; exit 1; }
	@if test -d "$(QUALIFICATION_BUILD)"; then \
	  links=$$(find "$(QUALIFICATION_BUILD)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked qualification build contents'; exit 1; }; \
	fi
build-qualification-report: guard-qualification-build
	$(CMAKE) -S scripts/qualification-report -B "$(QUALIFICATION_BUILD)" -DBUILD_TESTING=ON
	$(CMAKE) --build "$(QUALIFICATION_BUILD)" --parallel 1
check-qualification-report: build-qualification-report
	ctest --test-dir "$(QUALIFICATION_BUILD)" --output-on-failure
	$(PYTHON) -m unittest discover -s tests -p test_qualification_report.py -v
resource-report: build-qualification-report
	@test -n "$$QUALIFICATION_RESOURCES" || { echo 'Set QUALIFICATION_RESOURCES to a retained Docker counter window'; exit 1; }
	$(PYTHON) scripts/resource_report.py "$$QUALIFICATION_RESOURCES"
report-qualification: build-qualification-report
	@test -n "$(QUALIFICATION_CASE)" && test -n "$(QUALIFICATION_RESOURCES)" && test -n "$(QUALIFICATION_NATIVE)" && test -n "$(QUALIFICATION_LOCKS)" || { echo 'Set QUALIFICATION_CASE, QUALIFICATION_RESOURCES, QUALIFICATION_NATIVE and QUALIFICATION_LOCKS'; exit 1; }
	$(PYTHON) scripts/report.py "$(QUALIFICATION_CASE)" "$(QUALIFICATION_RESOURCES)" "$(QUALIFICATION_NATIVE)" "$(QUALIFICATION_LOCKS)" $(if $(QUALIFICATION_OUTPUT),--output "$(QUALIFICATION_OUTPUT)",)

.PHONY: report-native-http check-native-http-report
report-native-http: build-qualification-report
	@test -n "$(HTTP_COMPARISON)" && test -n "$(HTTP_FAULT)" && test -n "$(HTTP_OBSERVER)" && test -n "$(HTTP_BEFORE)" && test -n "$(HTTP_AFTER)" || { echo 'Set all five HTTP evidence paths'; exit 1; }
	$(PYTHON) projects/native-http/curate.py "$(HTTP_COMPARISON)" "$(HTTP_FAULT)" "$(HTTP_OBSERVER)" "$(HTTP_BEFORE)" "$(HTTP_AFTER)" $(if $(HTTP_OUTPUT),--output "$(HTTP_OUTPUT)",)
check-native-http-report: build-qualification-report
	$(PYTHON) -m unittest discover -s tests -p test_native_http_report.py -v
