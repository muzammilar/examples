export PYTHONPATH := $(CURDIR)/scripts:$(CURDIR)/tests
SHELL := /bin/sh
COMPOSE := docker compose --project-name postgres-customer-sharding
COUNT ?= 1000000
CUSTOMERS ?= 10000
WORKERS ?= 8
BATCH ?= 100
CHAOS_RATE ?= 25000
FAULT_SHARD ?= 0
export COUNT CUSTOMERS WORKERS BATCH CHAOS_RATE FAULT_SHARD
.NOTPARALLEL:
.PHONY: docker-up up images test verify failover chaos-replica-lag benchmark test-production status cli down docker-down unit-test

docker-up:
	$(COMPOSE) up --build -d --wait --wait-timeout 300
images:
	$(COMPOSE) build workload
up: images
	python3 scripts/control.py up
test:
	python3 scripts/control.py test
verify:
	python3 scripts/control.py verify
failover:
	python3 scripts/control.py failover
chaos-replica-lag:
	python3 scripts/control.py replica-lag
benchmark:
	python3 scripts/control.py benchmark
test-production:
	$(MAKE) test
	@for shard in 0 1 2; do $(MAKE) failover FAULT_SHARD=$$shard || exit 1; done
	@for shard in 0 1 2; do $(MAKE) chaos-replica-lag FAULT_SHARD=$$shard || exit 1; done
	$(MAKE) verify
unit-test:
	$(COMPOSE) build workload
	python3 -m unittest discover -s tests -p 'test_*.py'
status:
	$(COMPOSE) ps
	python3 scripts/control.py status
cli:
	$(COMPOSE) run --rm client psql -h pgdog -p 6432 -U postgres -d orders
down:
	python3 scripts/control.py down
docker-down:
	$(COMPOSE) --profile tools down --volumes --remove-orphans --rmi local
	@if docker image inspect postgres-customer-workload:dev >/dev/null 2>&1; then docker image rm postgres-customer-workload:dev; fi

CARGO ?= cargo
override SHARD_REPORT_SOURCE := scripts/shard-observation-report
override SHARD_REPORT_BUILD := .build/shard-observation-report
.PHONY: guard-shard-observation-report build-shard-observation-report check-shard-observation-report
test failover chaos-replica-lag benchmark unit-test: build-shard-observation-report
guard-shard-observation-report:
	@test ! -L scripts && test -f scripts/control.py && test ! -L scripts/control.py && test ! -L scripts/report.py && test ! -L scripts/shard_observations.py || { echo 'Expected local sharding controller sources' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(SHARD_REPORT_SOURCE)" && test ! -L "$(SHARD_REPORT_BUILD)" || { echo 'Shard reporter source and build paths must be real directories' >&2; exit 1; }
	@for directory in "$(SHARD_REPORT_SOURCE)" "$(SHARD_REPORT_BUILD)"; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo "Refuse linked shard reporter contents in $$directory" >&2; exit 1; }; \
	done
build-shard-observation-report: guard-shard-observation-report
	$(CARGO) build --locked --jobs 1 --manifest-path "$(SHARD_REPORT_SOURCE)/Cargo.toml" --target-dir "$(SHARD_REPORT_BUILD)"
check-shard-observation-report: build-shard-observation-report
	$(CARGO) fmt --manifest-path "$(SHARD_REPORT_SOURCE)/Cargo.toml" -- --check
	$(CARGO) clippy --locked --jobs 1 --all-targets --manifest-path "$(SHARD_REPORT_SOURCE)/Cargo.toml" --target-dir "$(SHARD_REPORT_BUILD)" -- -D warnings
	$(CARGO) test --locked --jobs 1 --manifest-path "$(SHARD_REPORT_SOURCE)/Cargo.toml" --target-dir "$(SHARD_REPORT_BUILD)"
	python3 -m unittest discover -s tests -p 'test_*.py'
