export PYTHONPATH := $(CURDIR)/scripts:$(CURDIR)/tests
COUNT ?= 2000000
CUSTOMER_COUNT ?= 10000
CONNECT_PORT ?= 8083
POSTGRES_PORT ?= 55432
KAFKA_BROKER_1_PORT ?= 29092
KAFKA_BROKER_2_PORT ?= 39092
KAFKA_BROKER_3_PORT ?= 49092
PROCESSOR_PORT ?= 8080
export CONNECT_PORT POSTGRES_PORT KAFKA_BROKER_1_PORT KAFKA_BROKER_2_PORT KAFKA_BROKER_3_PORT PROCESSOR_PORT CUSTOMER_COUNT

CONTROL := python3 scripts/enrichment_lifecycle.py

.PHONY: docker-up up kafka-topics connector processor demo test status logs cli down docker-down
.PHONY: prepare-workload workload-images probe-schema verify-history

docker-up up kafka-topics connector status logs cli down docker-down workload-images probe-schema verify-history:
	$(CONTROL) $@

processor: up

prepare-workload:
	python3 scripts/prepare_workload.py

# The witnessed baseline uses independent live readers and replays every ACK.
test: check-controls
	COUNT=$(COUNT) python3 scripts/enrichment_control.py baseline

demo: test

.NOTPARALLEL:
.PHONY: check-controls test-production chaos-broker chaos-connect chaos-processor chaos-postgres benchmark reconcile-prior inspect-compression
check-controls: check-order-history-report
	python3 -m unittest -v test_enrichment test_lifecycle test_compression

test-production: check-controls
	COUNT=$(COUNT) python3 scripts/enrichment_control.py test-production

chaos-broker: check-controls
	COUNT=$(COUNT) python3 scripts/enrichment_control.py broker

chaos-connect: check-controls
	COUNT=$(COUNT) python3 scripts/enrichment_control.py connect

chaos-processor: check-controls
	COUNT=$(COUNT) python3 scripts/enrichment_control.py processor

chaos-postgres: check-controls
	COUNT=$(COUNT) python3 scripts/enrichment_control.py postgres

benchmark: check-controls
	COUNT=$(COUNT) python3 scripts/enrichment_control.py benchmark

reconcile-prior: check-controls
	CASE_ID=$(CASE_ID) python3 scripts/enrichment_control.py reconcile-prior

inspect-compression: build-retained-history
	@python3 scripts/inspect_compression.py $(SEGMENTS)

include order-history-report/build.mk

# Retained failure/SQL evidence is adjudicated locally before destructive gates.
override RETAINED_BUILD := .build/retained-history
.PHONY: guard-retained-history build-retained-history check-retained-history
guard-retained-history:
	@test -d retained-history && test ! -L retained-history || { echo 'Expected owned retained-history source'; exit 1; }
	@invalid=$$(find retained-history ! -type d ! -type f -print -quit) || exit 1; \
	  test -z "$$invalid" || { echo 'Refuse non-regular retained-history source'; exit 1; }
	@test ! -L .build && test ! -L "$(RETAINED_BUILD)" || { echo 'Refuse linked retained-history build ancestry'; exit 1; }
	@if test -d "$(RETAINED_BUILD)"; then \
	  links=$$(find "$(RETAINED_BUILD)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked retained-history build contents'; exit 1; }; \
	fi
build-retained-history: guard-retained-history
	@$(CMAKE) -S retained-history -B "$(RETAINED_BUILD)" >&2
	@$(CMAKE) --build "$(RETAINED_BUILD)" --parallel 1 >&2
check-retained-history: build-retained-history
	python3 -m unittest -v test_retained_history test_custody test_finalization
check-controls: check-retained-history
docker-up down docker-down verify-history workload-images: build-retained-history

# Readiness collection stays Python; typed topology/CDC policy is read-only C++.
up status: build-retained-history check-order-history-report
.PHONY: check-native-health
check-native-health: build-retained-history check-order-history-report
	python3 -m unittest -v test_native_health test_storage_snapshot
check-controls: check-native-health
