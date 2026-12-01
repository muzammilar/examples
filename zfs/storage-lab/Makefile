export PYTHONPATH := $(CURDIR)/scripts:$(CURDIR)/tests
SHELL := /bin/sh
COMPOSE := docker compose
LOCAL_UID := $(shell id -u)
LOCAL_GID := $(shell id -g)
DISK_GIB ?= 16
DATA_MIB ?= 512
WRITE_MIB_S ?= 4
BENCH_MIB ?= 256
BENCH_SECONDS ?= 10
RESULTS_DIR ?= results/manual
SOURCE_ROOT ?=
SETUP ?= all
export LOCAL_UID LOCAL_GID DISK_GIB DATA_MIB WRITE_MIB_S BENCH_MIB BENCH_SECONDS RESULTS_DIR
export SOURCE_ROOT
RUN := python3 scripts/run.py
.NOTPARALLEL:
.PHONY: report test-production unit-test build keys docker-up up test mirror-test raidz2-test replication-test benchmark status cli down docker-down
keys:
	@mkdir -p state/ssh "$(RESULTS_DIR)"
	@test -f state/ssh/id_ed25519 || ssh-keygen -q -t ed25519 -N '' -f state/ssh/id_ed25519
build: keys build-recovery-report
	@digest=$$($(RUN) observer-source-sha256) && runtime=$$($(RUN) runtime-source-sha256) && OBSERVER_SOURCE_SHA256="$$digest" RUNTIME_SOURCE_SHA256="$$runtime" $(COMPOSE) build source

docker-up: build
	$(RUN) docker-up
up:
	@mkdir -p "$(RESULTS_DIR)"
	$(RUN) up
unit-test: check-report check-observer
	$(RUN) check-observer-image
	$(COMPOSE) run --rm --entrypoint python3 runner -m unittest discover -s /opt/lab/app -p 'test_*.py'

test: unit-test
	@mkdir -p "$(RESULTS_DIR)"
	$(RUN) test "$(SETUP)"
test-production:
	$(MAKE) test SETUP=all
mirror-test:
	$(MAKE) test SETUP=mirror
raidz2-test:
	$(MAKE) test SETUP=raidz2
replication-test:
	$(MAKE) test SETUP=replication
benchmark:
	@mkdir -p "$(RESULTS_DIR)"
	$(RUN) benchmark
status:
	$(COMPOSE) ps --all
	$(RUN) status
cli:
	$(COMPOSE) exec source ssh -i /keys/id_ed25519 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -p 2222 lab@127.0.0.1
down:
	$(RUN) down
docker-down:
	$(RUN) docker-down

report: guard-report-build
	@$(CARGO) run --quiet --locked --release --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)" -- "$$RESULTS_DIR"

CARGO ?= cargo
override OBSERVER_MANIFEST := app/zfs-observe/Cargo.toml
override OBSERVER_TARGET := .build/zfs-observe
.PHONY: build-observer check-observer
build-observer:
	@test ! -L app && test ! -L app/zfs-observe && test ! -L .build && test ! -L "$(OBSERVER_TARGET)" || { echo 'Observer source and build directories must be regular paths' >&2; exit 1; }
	@for directory in app/zfs-observe "$(OBSERVER_TARGET)"; do \
	  if test -d "$$directory"; then \
	    links=$$(find "$$directory" -type l -print -quit) && test -z "$$links" || { echo 'Refuse linked observer input' >&2; exit 1; }; \
	  fi; \
	done
	@$(CARGO) build --locked --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_TARGET)"
check-observer: build-observer
	$(CARGO) fmt --manifest-path "$(OBSERVER_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_TARGET)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(OBSERVER_MANIFEST)" --target-dir "$(OBSERVER_TARGET)" --all-targets -- -D warnings
	python3 -m unittest -v test_observe_process
	PYTHONPATH=app python3 -m unittest -v test_evidence test_lab
	python3 -m unittest -v test_lifecycle

override REPORT_MANIFEST := scripts/recovery-report/Cargo.toml
override REPORT_TARGET := .build/recovery-report
.PHONY: guard-report-build check-report
.PHONY: build-recovery-report replay-resources
up test benchmark status down docker-down: build-recovery-report
build-recovery-report: guard-report-build
	@$(CARGO) build --locked --release --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
replay-resources: build-recovery-report
	@"$(REPORT_TARGET)/release/zfs-recovery-report" --resources "$(RUN_DIR)"
guard-report-build:
	@test ! -L .build && test ! -L "$(REPORT_TARGET)" || { echo 'Report build paths must be real directories' >&2; exit 1; }
	@if test -d "$(REPORT_TARGET)"; then \
	  links=$$(find "$(REPORT_TARGET)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Report build contains a linked path' >&2; exit 1; }; \
	fi
check-report: guard-report-build
	$(CARGO) fmt --manifest-path "$(REPORT_MANIFEST)" -- --check
	$(CARGO) test --locked --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(REPORT_MANIFEST)" --target-dir "$(REPORT_TARGET)" --all-targets -- -D warnings
