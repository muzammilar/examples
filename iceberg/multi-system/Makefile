empty :=
space := $(empty) $(empty)
MODULE_DIRS := scripts tests $(sort $(wildcard projects/*/scripts projects/*/tests projects/*/*/scripts projects/*/*/tests))
export PYTHONPATH := $(subst $(space),:,$(addprefix $(CURDIR)/,$(MODULE_DIRS)))
SHELL := /bin/sh
DUCKDB_VERSION ?= 2.0.1
export DUCKDB_VERSION
ifneq ($(words $(DUCKDB_VERSION)),1)
$(error Select exactly one DUCKDB_VERSION)
endif
ifeq ($(filter 1.5.5 2.0.1,$(DUCKDB_VERSION)),)
$(error DUCKDB_VERSION must be 2.0.1 or the historical 1.5.5 lane)
endif
LAB_PROFILE ?= current
export LAB_PROFILE
LAB_VARIANT ?=
export LAB_VARIANT
ifneq ($(LAB_VARIANT),)
ifneq ($(LAB_VARIANT),http)
$(error LAB_VARIANT must be empty or http)
endif
ifneq ($(LAB_PROFILE),current)
$(error LAB_VARIANT=http requires LAB_PROFILE=current)
endif
endif
ifneq ($(words $(LAB_PROFILE)),1)
$(error Select exactly one LAB_PROFILE)
endif
ifeq ($(filter historical current,$(LAB_PROFILE)),)
$(error LAB_PROFILE must be historical or current)
endif
LAB_PROJECT := iceberg-multi-system$(if $(filter current,$(LAB_PROFILE)),-current,)
ifeq ($(LAB_VARIANT),http)
LAB_PROJECT := iceberg-multi-system-current-http
endif
COMPOSE := docker compose --project-directory "$(CURDIR)" --project-name $(LAB_PROJECT) --env-file /dev/null -f deploy/compose/docker-compose.yml -f config/generated/cluster.yml -f deploy/compose/docker-compose.recovery.yml
ifeq ($(DUCKDB_VERSION),2.0.1)
COMPOSE += -f deploy/compose/docker-compose.duckdb2.yml
endif
ifeq ($(LAB_PROFILE),current)
ifneq ($(DUCKDB_VERSION),2.0.1)
$(error The current lab requires DuckDB 2.0.1)
endif
COMPOSE += -f deploy/compose/docker-compose.storage-current.yml -f deploy/compose/docker-compose.maintenance-current.yml -f deploy/compose/docker-compose.current.yml
RESULTS_DIR ?= results/$(if $(filter http,$(LAB_VARIANT)),current-http,current)/manual
endif
QUERY_RUNS ?= 20
export QUERY_RUNS
ROWS ?= 2000000
HTTP_COLD_CASE ?=
export HTTP_COLD_CASE
CUSTOMERS ?= 10000
BATCH_ROWS ?= 100000
TARGET_FILE_BYTES ?= 134217728
TABLE ?= lab.events
RESULTS_DIR ?= results/manual
export ROWS CUSTOMERS BATCH_ROWS TARGET_FILE_BYTES TABLE RESULTS_DIR
RECOVERY_ROWS ?= 2000000
RECOVERY_BATCH_ROWS ?= 10000
RECOVERY_WRITERS ?= 2
RECOVERY_TIMEOUT_S ?= 10
RECOVERY_DELAY_MS ?= 1000
RECOVERY_VISIBILITY_S ?= 30
RECOVERY_VERIFY_TIMEOUT_S ?= 300
export RECOVERY_ROWS RECOVERY_BATCH_ROWS RECOVERY_WRITERS RECOVERY_TIMEOUT_S
export RECOVERY_DELAY_MS RECOVERY_VISIBILITY_S RECOVERY_VERIFY_TIMEOUT_S
LOCAL_UID := $(shell id -u)
export LOCAL_UID
LOCAL_USER := $(shell id -u):$(shell id -g)
CLUSTER_DATA_CPUS ?= 0.5
export CLUSTER_DATA_CPUS
CLUSTER_NODES := $(foreach shard,1 2 3,$(foreach replica,1 2 3,ch$(shard)$(replica))) keeper1 keeper2 keeper3
RUN := $(COMPOSE) run --rm --user $(LOCAL_USER)
.NOTPARALLEL:

.PHONY: prepare unit-test config test-case cluster-up cluster-down cluster-test cluster-failure-test
.PHONY: docker-up up test probe load verify compact status cli down docker-down
.PHONY: recovery-unit-test storage-crash compactor-crash manifest-io verify-history retire-failed-case test-production

docker-up: config
	@docker info >/dev/null
	$(COMPOSE) up -d --wait storage

prepare:
	python3 scripts/prepare.py

ifeq ($(LAB_VARIANT),http)
up: config build-http
	$(COMPOSE) up -d --wait storage clickhouse
	@mkdir -p "$(RESULTS_DIR)"
else
up: config prepare
	$(COMPOSE) build runner compactor ch-workload compaction-upload-gate
	$(COMPOSE) up -d --wait storage clickhouse
	@mkdir -p "$(RESULTS_DIR)"
endif

ARCH ?= all
export ARCH

unit-test: config prepare
	$(MAKE) recovery-unit-test
	$(COMPOSE) build runner
	docker run --rm --network none --cpus=2 --memory=1g --memory-swap=1g --user $(LOCAL_USER) -e GOMAXPROCS=2 -e GOCACHE=/tmp/go-cache -e GOMODCACHE=/tmp/go-mod-cache -v "$(CURDIR)/.build/clickhouse-archive-workload:/src:ro" -w /src golang:1.27.4-bookworm go test ./...

.PHONY: build-duckdb-body-oracle build-scanner-witness recovery-unit-test
build-duckdb-body-oracle:
	$(MAKE) -C projects/duckdb-iceberg build-body-oracle

build-scanner-witness:
	$(MAKE) -C projects/duckdb-clickhouse/clickhouse-scanner build-witness-report

recovery-unit-test: build-recovery-operation-report build-original-evidence build-duckdb-body-oracle build-scanner-witness
	python3 -c 'import sys; sys.exit(None if sys.version_info >= (3, 11) else "Recovery controls require Python 3.11+; check the python3 selected by Make")'
	LAB_PROFILE=historical LAB_VARIANT= python3 -m unittest $(basename $(notdir $(wildcard tests/test_*.py projects/*/tests/test_*.py)))

.PHONY: preserve-failed-case check-failed-preservation
preserve-failed-case: recovery-unit-test ## Seal reviewed original failures and independent restore proofs; does not authorize teardown
	python3 scripts/failed_preservation.py "$(FAILED_CASE)"

check-failed-preservation: recovery-unit-test ## Offline replay of the latest preservation receipt; no teardown
	python3 scripts/failed_preservation.py --replay "$(FAILED_CASE)"

.PHONY: duckdb-maintenance duckdb-rejections duckdb-conflicts duckdb-clickhouse duckdb-clickhouse-read-repro
duckdb-maintenance: config recovery-unit-test ## Native DuckDB v2 compaction, rollback, retained snapshot and no-op checks
	python3 projects/duckdb-iceberg/scripts/duckdb_maintenance.py

duckdb-rejections: config recovery-unit-test ## Native pending-write/schema and v3 compaction rejection controls
	python3 projects/duckdb-iceberg/scripts/duckdb_maintenance.py --rejections

duckdb-conflicts: config recovery-unit-test ## Append after native rewrite staging; reject stale commit and replan
	python3 projects/duckdb-iceberg/scripts/duckdb_maintenance.py --conflicts

duckdb-clickhouse-native: config recovery-unit-test ## Preserved legacy clickhouse_scanner round-trip regression
	python3 projects/duckdb-iceberg/scripts/duckdb_maintenance.py --connector

.PHONY: duckdb-clickhouse-native
duckdb-clickhouse: duckdb-clickhouse-http ## Active DuckDB -> ClickHouse -> Iceberg route uses HTTP

duckdb-clickhouse-read-repro: config recovery-unit-test ## Read-only generated-row regression: compare one and two DuckDB scan threads
	python3 projects/duckdb-iceberg/scripts/duckdb_maintenance.py --connector-read

storage-crash: build-recovery-operation-report config recovery-unit-test
	python3 scripts/recovery_control.py storage-crash

compactor-crash: build-compactor-evidence build-recovery-operation-report config recovery-unit-test
	python3 projects/compactor-recovery/scripts/compactor_control.py

CMAKE ?= cmake
override OPERATION_BUILD := .build/recovery-operation-report
RECOVERY_CASE ?=
export RECOVERY_CASE
.PHONY: guard-operation-build build-recovery-operation-report check-recovery-operation-report replay-recovery-operations
guard-operation-build:
	@test ! -L .build && test ! -L "$(OPERATION_BUILD)" || { echo 'Refuse a linked operation report build path'; exit 1; }
	@if test -d "$(OPERATION_BUILD)"; then \
	  links=$$(find "$(OPERATION_BUILD)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Operation report build contains a linked path'; exit 1; }; \
	fi
build-recovery-operation-report: guard-operation-build
	$(CMAKE) -S scripts/recovery-operation-report -B "$(OPERATION_BUILD)" -DBUILD_TESTING=ON
	$(CMAKE) --build "$(OPERATION_BUILD)" --parallel 1
check-recovery-operation-report: build-recovery-operation-report
	ctest --test-dir "$(OPERATION_BUILD)" --output-on-failure
replay-recovery-operations: guard-operation-build
	@test -n "$$RECOVERY_CASE" || { echo 'Set RECOVERY_CASE to a saved recovery case directory'; exit 1; }
	@test -x "$(OPERATION_BUILD)/recovery-operation-report" || { echo 'Run make build-recovery-operation-report first'; exit 1; }
	@"$(OPERATION_BUILD)/recovery-operation-report" "$$RECOVERY_CASE"

MANIFEST_CASE ?=
MANIFEST_INSPECTION ?=
MANIFEST_VERIFICATION ?=
manifest-io: build-manifest-assessor config recovery-unit-test
	python3 projects/manifest-interop/scripts/manifest_control.py --case "$(MANIFEST_CASE)" $(if $(MANIFEST_INSPECTION),--inspection-id "$(MANIFEST_INSPECTION)") $(if $(MANIFEST_VERIFICATION),--verification-id "$(MANIFEST_VERIFICATION)")

.PHONY: build-manifest-assessor
build-manifest-assessor:
	$(MAKE) -C projects/manifest-interop build-probe-replay

verify-history: build-compactor-evidence build-original-evidence config recovery-unit-test
	python3 scripts/recovery_cleanup.py verify-history

retire-failed-case: build-original-evidence config recovery-unit-test
	python3 scripts/recovery_cleanup.py retire-failed-case --case "$(FAILED_CASE)" --source-manifest "$(SOURCE_MANIFEST)" --original-manifest "$(ORIGINAL_MANIFEST)" --completed-verification "$(COMPLETED_VERIFICATION)"

test-production:
	$(MAKE) storage-crash
	$(MAKE) verify-history
	$(MAKE) compactor-crash
	$(MAKE) verify-history

ifeq ($(LAB_VARIANT),http)
test: duckdb-clickhouse-http
else
test: config unit-test
	sh scripts/test.sh "$(ARCH)"
endif

test-case: config
ifeq ($(ARCH),duck-direct)
	$(RUN) runner load
	$(RUN) -e REPORT_NAME=before-compaction runner verify
	$(MAKE) compact
	$(RUN) -e REPORT_NAME=after-compaction runner verify
else ifeq ($(ARCH),ch-direct)
	$(RUN) ch-workload direct
	$(RUN) runner verify
	$(MAKE) compact
	$(RUN) -e REPORT_NAME=after-compaction runner verify
else ifeq ($(ARCH),ch-archive)
	$(RUN) ch-workload archive
	$(RUN) -e ROWS=$$(( $(ROWS) / 2 )) runner verify
	$(MAKE) compact
	$(RUN) -e ROWS=$$(( $(ROWS) / 2 )) -e REPORT_NAME=after-compaction runner verify
else ifeq ($(ARCH),duck-archive)
	$(RUN) runner duck-archive
	$(MAKE) compact
	$(RUN) -e ROWS=$$(( $(ROWS) / 2 )) -e REPORT_NAME=after-compaction runner verify
else ifeq ($(ARCH),ch-sharded)
	$(MAKE) cluster-test cluster-failure-test
else
	@echo 'invalid ARCH'; exit 2
endif

probe: config
	$(RUN) runner probe

load: config
	@mkdir -p "$(RESULTS_DIR)"
	$(RUN) runner load

verify: config
	$(RUN) runner verify

compact: config
	@mkdir -p "$(RESULTS_DIR)"
	$(RUN) compactor

config:
	python3 scripts/lab_profiles.py
	python3 scripts/cluster-config.py

cluster-up: config
	$(COMPOSE) --profile cluster up -d --wait

cluster-down: config
	$(COMPOSE) --profile cluster stop $(CLUSTER_NODES)

cluster-test: load
	$(MAKE) compact
	$(MAKE) cluster-up
	$(RUN) runner verify
	$(RUN) runner native

cluster-failure-test: config
	$(COMPOSE) stop ch21
	$(RUN) runner append-source
	$(RUN) -e ROWS=$$(( $(ROWS) + $(BATCH_ROWS) )) -e SKIP_NODE=ch21 runner native-stage
	$(COMPOSE) up -d --wait ch21
	$(RUN) runner native-recover

status:
	$(COMPOSE) ps --all

cli:
	$(COMPOSE) exec clickhouse clickhouse-client --password local-reader

down: build-compactor-evidence build-original-evidence
	python3 scripts/recovery_cleanup.py down

docker-down: build-compactor-evidence build-original-evidence
	python3 scripts/recovery_cleanup.py docker-down

.PHONY: benchmark benchmark-case
benchmark: config
	sh scripts/test.sh "$(ARCH)" benchmark-case
benchmark-case: config
ifeq ($(ARCH),ch-sharded)
	$(MAKE) cluster-test
	$(RUN) -e BENCH_NATIVE=true runner benchmark
else
	$(MAKE) test-case ARCH="$(ARCH)"
	$(RUN) -e ROWS=$$(( $(ROWS) $(if $(filter ch-archive duck-archive,$(ARCH)),/ 2,+ 0) )) runner benchmark
endif

.PHONY: cold-storage
cold-storage: config recovery-unit-test ## Cold checkpoint and byte-identical restore, retaining original state
	python3 projects/cold-storage-recovery/scripts/cold_storage.py

COLD_CHECKPOINT ?=
COLD_CASE ?=
COLD_VERIFICATION ?=
.PHONY: cold-readback
cold-readback: config recovery-unit-test ## Reconcile one witnessed table on its separate restored volume
	@test -n "$(COLD_CHECKPOINT)" -a -n "$(COLD_CASE)" -a -n "$(COLD_VERIFICATION)" || (echo 'Set COLD_CHECKPOINT, COLD_CASE and COLD_VERIFICATION'; exit 1)
	python3 projects/cold-storage-recovery/scripts/cold_readback.py --checkpoint "$(COLD_CHECKPOINT)" --case "$(COLD_CASE)" --verification "$(COLD_VERIFICATION)"

COLD_READBACK ?=
.PHONY: cold-readback-cleanup cold-checkpoint-cleanup cold-upgrade
cold-readback-cleanup: config recovery-unit-test ## Remove verified stopped readback containers, network and query cache volume
	@test -n "$(COLD_READBACK)" || (echo 'Set COLD_READBACK'; exit 1)
	python3 projects/cold-storage-recovery/scripts/cold_cleanup.py --readback "$(COLD_READBACK)"

cold-checkpoint-cleanup: config recovery-unit-test ## Remove recorded stopped checkpoint utilities, retaining all volumes and archives
	@test -n "$(COLD_CHECKPOINT)" || (echo 'Set COLD_CHECKPOINT'; exit 1)
	python3 projects/cold-storage-recovery/scripts/cold_cleanup.py --checkpoint "$(COLD_CHECKPOINT)"

cold-upgrade: config recovery-unit-test ## Reconcile a restored table with pinned SeaweedFS 4.54; refuse implicit downgrade
	@test -n "$(COLD_CHECKPOINT)" -a -n "$(COLD_CASE)" -a -n "$(COLD_VERIFICATION)" || (echo 'Set COLD_CHECKPOINT, COLD_CASE and COLD_VERIFICATION'; exit 1)
	python3 projects/cold-storage-recovery/scripts/cold_upgrade.py --checkpoint "$(COLD_CHECKPOINT)" --case "$(COLD_CASE)" --verification "$(COLD_VERIFICATION)"

.PHONY: archive-compound-case archive-prefault-case
archive-compound-case: build-original-evidence config recovery-unit-test ## Preserve the known failed compound case without passing its live test
	@test -n "$(FAILED_CASE)" || (echo 'Set FAILED_CASE to the registered compound-failure case'; exit 1)
	python3 scripts/recovery_cleanup.py archive-compound-case --case "$(FAILED_CASE)"

export FAILED_CASE COMPLETED_VERIFICATION
archive-prefault-case: build-original-evidence config recovery-unit-test ## Preserve the failed baseline and its completed independent audit
	@test -n "$$FAILED_CASE" && test -n "$$COMPLETED_VERIFICATION" || { echo 'Set FAILED_CASE and COMPLETED_VERIFICATION'; exit 1; }
	python3 scripts/recovery_cleanup.py archive-prefault-case --case "$$FAILED_CASE" --completed-verification "$$COMPLETED_VERIFICATION"

.PHONY: build-current-compactor
build-current-compactor: config prepare ## Build the compatible Spark 4.1.4 / Iceberg 1.12.0 lane without starting services
	$(COMPOSE) -f deploy/compose/docker-compose.maintenance-current.yml build compactor

.PHONY: test-current-compactor
test-current-compactor: config recovery-unit-test ## Offline 2M-row compaction, append and retained-snapshot correctness on the current maintenance image
	python3 projects/duckdb-iceberg/scripts/maintenance_control.py

.PHONY: duckdb-clickhouse-partial
duckdb-clickhouse-partial: config recovery-unit-test ## Observe partial remote inserts and blind retry after conversion errors
	python3 projects/duckdb-iceberg/scripts/duckdb_maintenance.py --connector-partial

.PHONY: duckdb-clickhouse-crash
duckdb-clickhouse-crash: config recovery-unit-test ## Independent live DuckDB writers/readers across a retained-volume ClickHouse SIGKILL
	python3 projects/duckdb-iceberg/scripts/duckdb_maintenance.py --connector-crash

.PHONY: duckdb-clickhouse-dependencies build-dependency-fault
build-dependency-fault: config ## Build the isolated native network-fault helper
	python3 -c 'import recovery_control as c; c.local_docker(); print(c.call(c.COMPOSE + ["build", "dependency-fault"], timeout=240))'

duckdb-clickhouse-dependencies: config recovery-unit-test build-dependency-fault ## Separate S3/catalog port isolation with live DuckDB hot reads/writes
	python3 projects/duckdb-iceberg/scripts/duckdb_maintenance.py --connector-dependencies

.PHONY: connector-compactor-probe
connector-compactor-probe: config recovery-unit-test ## Read-only Spark/Iceberg compatibility gate for a preserved CH-written probe
	python3 projects/duckdb-clickhouse/clickhouse-scanner/scripts/connector_compactor_probe.py "$(SOURCE_CASE)"

.PHONY: connector-concurrent
connector-concurrent: config recovery-unit-test ## Full native rewrite with independent DuckDB hot/cold writers and readers
	python3 projects/duckdb-iceberg/scripts/duckdb_maintenance.py --connector-concurrent

.PHONY: connector-concurrent-recheck
connector-concurrent-recheck: config recovery-unit-test ## Recheck durable cold journals and all current hot/cold ACKs without rewriting
	python3 projects/duckdb-clickhouse/clickhouse-scanner/scripts/connector_concurrent.py "$(CASE)"

.PHONY: cold-memory-diagnostic
cold-memory-diagnostic: config recovery-unit-test ## Read-only native full-table isolation at fixed caps; not a concurrent-recovery qualification
	python3 projects/cold-storage-recovery/scripts/cold_memory.py "$(CASE)"

.PHONY: cold-memory-blocks
cold-memory-blocks: config recovery-unit-test ## Isolate bounded Parquet output block sizing on the same retained table
	python3 projects/cold-storage-recovery/scripts/cold_memory.py "$(CASE)" --blocks

.PHONY: connector-read-isolation
connector-read-isolation: config recovery-unit-test ## Preserve streamed predicate flags and compare full locally materialized bodies
	python3 projects/duckdb-iceberg/scripts/duckdb_maintenance.py --connector-read-isolation

.PHONY: build-http check-http-verifier duckdb-clickhouse-http-read duckdb-clickhouse-http
build-http: config ## Build the separate signed HTTP application image; keeps legacy images
	python3 projects/duckdb-clickhouse/http/scripts/build_http.py

check-http-verifier:
	$(MAKE) -C projects/duckdb-clickhouse/http check-verifier

duckdb-clickhouse-http-read: config recovery-unit-test build-http ## Check full generated bodies through core httpfs with one and two threads
	python3 projects/duckdb-iceberg/scripts/duckdb_maintenance.py --connector-http-read

duckdb-clickhouse-http: check-http-verifier config recovery-unit-test build-http ## HTTP writes and complete hot/cold/restored readback through DuckDB
	python3 projects/duckdb-iceberg/scripts/duckdb_maintenance.py --connector-http

.PHONY: duckdb-clickhouse-http-hot
duckdb-clickhouse-http-hot: check-http-verifier config recovery-unit-test build-http ## Two-million-row HTTP writes/reads plus independent native readback; no Iceberg mutations
	python3 projects/duckdb-iceberg/scripts/duckdb_maintenance.py --connector-http-hot

.PHONY: build-compactor-evidence
build-compactor-evidence:
	$(MAKE) -C projects/compactor-recovery build-evidence-check

.PHONY: build-original-evidence
build-original-evidence:
	$(MAKE) -C projects/cold-storage-recovery build-original-evidence
