export PYTHONPATH := $(CURDIR)/scripts:$(CURDIR)/tests
SHELL := /bin/sh
COMPOSE := docker compose --project-name postgres-citus-orders
COUNT ?= 1000000
CUSTOMERS ?= 10000
WORKERS ?= 8
BATCH ?= 100
CHAOS_RATE ?= 25000
FAULT_SHARD ?= 1
ANALYTICS_QUERIES ?= 25
ANALYTICS_REQUESTS ?= 200
export COUNT CUSTOMERS WORKERS BATCH CHAOS_RATE FAULT_SHARD ANALYTICS_QUERIES ANALYTICS_REQUESTS
.NOTPARALLEL:
.PHONY: docker-up images up test verify benchmark failover failover-coordinator chaos-replica-lag scale-out scale-in tenant-analytics test-production unit-test status cli down docker-down

docker-up:
	$(COMPOSE) up --build -d --wait --wait-timeout 300
images:
	$(COMPOSE) build workload
up: build-placement-audit images
	python3 scripts/control.py up
test:
	python3 scripts/control.py test
	$(MAKE) tenant-analytics
verify:
	python3 scripts/control.py verify
benchmark:
	python3 scripts/control.py benchmark
failover:
	python3 scripts/control.py failover
failover-coordinator:
	$(MAKE) failover FAULT_SHARD=0
chaos-replica-lag:
	python3 scripts/control.py replica-lag
scale-out:
	python3 scripts/control.py scale-out
scale-in:
	python3 scripts/control.py scale-in
tenant-analytics:
	python3 scripts/control.py analytics
test-production:
	$(MAKE) test
	@for group in 0 1 2 3; do $(MAKE) failover FAULT_SHARD=$$group || exit 1; done
	@for group in 0 1 2 3; do $(MAKE) chaos-replica-lag FAULT_SHARD=$$group || exit 1; done
	$(MAKE) scale-out
	$(MAKE) tenant-analytics
	$(MAKE) scale-in
	$(MAKE) verify
unit-test:
	$(COMPOSE) build workload
	python3 -m unittest discover -s tests -p 'test_*.py'
status:
	$(COMPOSE) --profile scale ps
	python3 scripts/control.py status
cli:
	$(COMPOSE) run --rm client psql -h router -U postgres -d postgres
down:
	python3 scripts/control.py down
docker-down:
	$(COMPOSE) --profile scale --profile tools down --volumes --remove-orphans --rmi local
	@for image in postgres-citus-workload:dev postgres-citus-patroni:dev; do if docker image inspect $$image >/dev/null 2>&1; then docker image rm $$image || exit 1; fi; done

.PHONY: test-placement-guard
test-placement-guard:
	python3 scripts/placement_guard.py

CARGO ?= cargo
override SHARD_REPORT_SOURCE := scripts/shard-observation-report
override SHARD_REPORT_BUILD := .build/shard-observation-report
override SHARD_REPORT_LINK := ../../../postgres/customer-sharding/scripts/shard-observation-report
override SHARD_BRIDGE_LINK := ../../../postgres/customer-sharding/scripts/shard_observations.py
.PHONY: guard-shard-observation-report build-shard-observation-report check-shard-observation-report
test benchmark failover failover-coordinator chaos-replica-lag scale-out scale-in unit-test: build-shard-observation-report
guard-shard-observation-report:
	@test ! -L scripts && test -f scripts/control.py && test ! -L scripts/control.py && test -f scripts/report.py && test ! -L scripts/report.py || { echo 'Expected local sharding controller sources' >&2; exit 1; }
	@test "$$(readlink "$(SHARD_REPORT_SOURCE)")" = "$(SHARD_REPORT_LINK)" && test "$$(readlink scripts/shard_observations.py)" = "$(SHARD_BRIDGE_LINK)" || { echo 'Expected the tracked shard reporter links' >&2; exit 1; }
	@root=$$(cd ../.. && pwd -P) && source=$$(cd "$(SHARD_REPORT_SOURCE)" && pwd -P) && test "$$source" = "$$root/postgres/customer-sharding/scripts/shard-observation-report" && test -f "$$root/postgres/customer-sharding/scripts/shard_observations.py" && test ! -L "$$root/postgres/customer-sharding/scripts/shard_observations.py" || { echo 'Shard reporter source escaped the checkout' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(SHARD_REPORT_BUILD)" || { echo 'Shard reporter build paths must be real directories' >&2; exit 1; }
	@for directory in "$(SHARD_REPORT_SOURCE)/" "$(SHARD_REPORT_BUILD)"; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo "Refuse linked shard reporter contents in $$directory" >&2; exit 1; }; \
	done
build-shard-observation-report: guard-shard-observation-report
	$(CARGO) build --locked --jobs 1 --manifest-path "$(SHARD_REPORT_SOURCE)/Cargo.toml" --target-dir "$(SHARD_REPORT_BUILD)"
check-shard-observation-report: build-shard-observation-report
	python3 -m unittest discover -s tests -p 'test_report.py'

CMAKE ?= cmake
.PHONY: guard-placement-audit build-placement-audit check-placement-audit
up test verify benchmark failover failover-coordinator chaos-replica-lag scale-out scale-in tenant-analytics status down unit-test test-placement-guard: build-placement-audit
guard-placement-audit:
	@test ! -L .build && test ! -L .build/placement-audit && test ! -L scripts || { echo 'Expected local placement audit ancestry' >&2; exit 1; }
	@for source in scripts/control.py scripts/report.py scripts/placement_evidence.py scripts/placement_guard.py; do \
	  test -f "$$source" && test ! -L "$$source" || { echo "Expected local placement controller: $$source" >&2; exit 1; }; \
	done
	@for directory in placement-audit .build/placement-audit; do \
	  test ! -L "$$directory" && { test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; }; } || { echo 'Refuse linked placement audit contents' >&2; exit 1; }; \
	done
build-placement-audit: guard-placement-audit
	$(CMAKE) -S placement-audit -B .build/placement-audit -DCMAKE_BUILD_TYPE=Release
	$(CMAKE) --build .build/placement-audit --parallel 1
check-placement-audit: build-placement-audit
	python3 -m unittest discover -s tests -p 'test_control.py'
	python3 -m unittest discover -s tests -p 'test_placement_evidence.py'
