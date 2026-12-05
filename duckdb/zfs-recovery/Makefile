override DUCKLAB_ROOT := $(shell pwd -P)
override PYTHONPATH := $(DUCKLAB_ROOT)/scripts:$(DUCKLAB_ROOT)/tests
export PYTHONPATH
SHELL := /bin/sh
.DEFAULT_GOAL := keys
override DUCKLAB_COMPOSE_FILES := --file "$(DUCKLAB_ROOT)/docker-compose.yml"
ifneq ($(strip $(COMPOSE_FILE)),)
ifeq ($(COMPOSE_FILE),$(DUCKLAB_ROOT)/docker-compose.yml:$(DUCKLAB_ROOT)/deploy/compose.python.yml)
override DUCKLAB_COMPOSE_FILES += --file "$(DUCKLAB_ROOT)/deploy/compose.python.yml"
else ifneq ($(COMPOSE_FILE),$(DUCKLAB_ROOT)/docker-compose.yml)
$(error COMPOSE_FILE must select this example's base file or documented legacy profile)
endif
endif
override COMPOSE := docker compose --env-file /dev/null --project-name duckdb-zfs-recovery --project-directory "$(DUCKLAB_ROOT)" $(DUCKLAB_COMPOSE_FILES)
LOCAL_UID := $(shell id -u)
LOCAL_GID := $(shell id -g)
export LOCAL_UID LOCAL_GID
DISK_GIB ?= 16
BENCH_ROWS ?= 200000
QUERY_RUNS ?= 20
export DISK_GIB BENCH_ROWS QUERY_RUNS
ROWS ?= 2000000
CUSTOMERS ?= 10000
BATCH_ROWS ?= 10000
CLIENTS ?= 4
BATCH_DELAY_MS ?= 1000
LIVE_BATCH_ROWS ?= 1000
LIVE_WRITE_DELAY_S ?= 0.5
FAILED_SUITE ?=
LIVE_CASE ?=
RESULTS_DIR ?= results/manual
export ROWS CUSTOMERS BATCH_ROWS CLIENTS BATCH_DELAY_MS RESULTS_DIR
export LIVE_BATCH_ROWS LIVE_WRITE_DELAY_S
HISTORY_RUNTIME ?= python
export HISTORY_RUNTIME
ARCHIVE_RUNTIME ?= python
export ARCHIVE_RUNTIME
override DUCKLAB_ARCHIVE_IMAGE_REF := duckdb-zfs-archive-controller:dev
export DUCKLAB_ARCHIVE_IMAGE_REF
override DUCKLAB_TOOLS_IMAGE_REF := duckdb-zfs-recovery-tools:dev
export DUCKLAB_TOOLS_IMAGE_REF
override RUN := $(COMPOSE) run --rm --name duckdb-zfs-recovery-controller controller
.NOTPARALLEL:
.PHONY: docker-up up test disk-test crash-test replica-test benchmark status cli down docker-down keys check-controls test-production report-production verify-archives check-native-export check-native-fencing retire-failed-suite
.PHONY: boot-profile-check key-path-check
key-path-check:
	python3 scripts/production.py key-path-check

keys: key-path-check
	@mkdir -p state/ssh "$(RESULTS_DIR)"
	@test -f state/ssh/id_ed25519 || ssh-keygen -q -t ed25519 -N '' -f state/ssh/id_ed25519

boot-profile-check: native-build
	python3 scripts/production.py boot-profile-check

docker-up: boot-profile-check keys
	$(COMPOSE) build primary controller
	$(COMPOSE) up -d --wait primary standby

up: boot-profile-check
	@mkdir -p "$(RESULTS_DIR)"
	$(RUN) up

test: boot-profile-check check-controls check-native-export check-native-fencing
	python3 scripts/production.py full-test

verify-archives: boot-profile-check host-archive-build
ifeq ($(ARCHIVE_RUNTIME),cpp)
	@python3 scripts/production.py archive-image-id >/dev/null
	$(COMPOSE) --profile tools build archive-controller
endif
	python3 scripts/production.py verify-archives

disk-test: boot-profile-check
	@mkdir -p "$(RESULTS_DIR)"
	python3 scripts/production.py register-fixture
	$(RUN) disk-test

crash-test: native-build boot-profile-check
	@mkdir -p "$(RESULTS_DIR)"
	python3 scripts/production.py crash

check-controls: native-build
	python3 -m unittest discover -s app -p 'test_*.py'
	python3 -m unittest test_production test_runtime_admission test_suite_completion test_fixture_selection test_host_archive

check-native-export: key-path-check
	$(COMPOSE) run --rm --entrypoint /opt/venv/bin/python controller /opt/lab/app/export_control.py
	docker run --rm --pull=never --network none --read-only --entrypoint /opt/venv/bin/python $(DUCKLAB_TOOLS_IMAGE_REF) /opt/lab/app/catalogue_control.py

check-native-fencing: key-path-check
	$(COMPOSE) run --rm --entrypoint /opt/venv/bin/python controller /opt/lab/app/fencing_control.py

retire-failed-suite: native-build key-path-check
	@test -n "$(FAILED_SUITE)" || { echo 'Set FAILED_SUITE=results/<run>/full-suite-<id>'; exit 1; }
	python3 scripts/production.py retire-failed-suite "$(FAILED_SUITE)"

test-production: test

report-production: native-build
	@test -n "$(LIVE_CASE)" || { echo 'Set LIVE_CASE=results/<run>/live/<case>'; exit 1; }
	python3 scripts/production.py report "$(LIVE_CASE)"

replica-test: boot-profile-check
	@mkdir -p "$(RESULTS_DIR)"
	python3 scripts/production.py register-fixture
	$(COMPOSE) up -d --wait standby
	$(RUN) replica-test

benchmark: boot-profile-check
	@mkdir -p "$(RESULTS_DIR)"
	python3 scripts/production.py register-fixture
	$(RUN) benchmark
	$(MAKE) verify-archives

status: key-path-check
	$(COMPOSE) ps --all
	$(RUN) status

cli: key-path-check
	$(COMPOSE) exec primary ssh -i /keys/id_ed25519 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -p 2222 lab@127.0.0.1

down: native-build
	python3 scripts/production.py down-preflight
	$(RUN) down

docker-down: native-build
	python3 scripts/production.py teardown-guard
	@set -e; \
	  archive_image=$$(python3 scripts/production.py archive-image-id); \
	  $(COMPOSE) --profile tools down --volumes --remove-orphans; \
	  if [ -n "$$archive_image" ]; then docker image rm "$$archive_image"; fi
	@if docker image inspect duckdb-zfs-lab:dev >/dev/null 2>&1; then docker image rm duckdb-zfs-lab:dev; fi
	@if docker image inspect "$(DUCKLAB_TOOLS_IMAGE_REF)" >/dev/null 2>&1; then docker image rm "$(DUCKLAB_TOOLS_IMAGE_REF)"; fi
	python3 scripts/production.py verify-teardown
	@python3 scripts/production.py key-path-check && rm -f state/ssh/id_ed25519 state/ssh/id_ed25519.pub
	@rmdir state/ssh state 2>/dev/null || true

# Build the active host archive oracle; guest controllers remain Python.
.PHONY: native-build native-check
native-build:
	@test ! -L .build && test ! -L .build/recovery-audit || { echo 'Refuse linked native build path'; exit 1; }
	@test ! -L recovery-audit || { echo 'Refuse linked native source path'; exit 1; }
	@mkdir -p .build/recovery-audit
	@test "$$(cd .build/recovery-audit && pwd -P)" = "$$(pwd -P)/.build/recovery-audit" || { echo 'Native build escaped owned space'; exit 1; }
	@links=$$(find recovery-audit .build/recovery-audit -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked native source or build files'; exit 1; }
	cmake -S recovery-audit -B .build/recovery-audit -DCMAKE_BUILD_TYPE=Debug
	cmake --build .build/recovery-audit --parallel 1

native-check: native-build
	ctest --test-dir .build/recovery-audit --output-on-failure

.PHONY: native-replay native-replay-retirement
native-replay: native-build
	@test -n "$(ARCHIVE)" || { echo 'Set ARCHIVE=results/<run>/archive-verification-<id>'; exit 1; }
	python3 scripts/production.py replay-archive "$(ARCHIVE)"

native-replay-retirement: native-build
	@test -n "$(FAILED_SUITE)" || { echo 'Set FAILED_SUITE=results/<run>/full-suite-<id>'; exit 1; }
	python3 scripts/production.py replay-retirement "$(FAILED_SUITE)"

# Read-only native host observations; no existing mutation caller uses this path.
.PHONY: native-host-build native-host-check native-fixture-identity
native-host-build:
	@test ! -L .build && test ! -L .build/host-control || { echo 'Refuse linked host build path'; exit 1; }
	@mkdir -p .build/host-control
	@test "$$(cd .build/host-control && pwd -P)" = "$$(pwd -P)/.build/host-control" || { echo 'Host build escaped owned space'; exit 1; }
	cmake -S host-control -B .build/host-control -DCMAKE_BUILD_TYPE=Debug
	cmake --build .build/host-control --parallel 1

native-host-check: native-host-build
	ctest --test-dir .build/host-control --output-on-failure

native-fixture-identity: native-host-build
	@test -n "$(EVIDENCE)" || { echo 'Set EVIDENCE=.build/host-control/fixture-<unique-id> and DUCKLAB_DOCKER_HOST=unix:///local/docker.sock'; exit 1; }
	.build/host-control/ducklab-host fixture-identity "$(EVIDENCE)"

# Opt-in offline draft controls only; never starts QEMU or changes entrypoints.
.PHONY: native-boot-check
native-boot-check:
	@test ! -L .build && test ! -L .build/vm-boot || { echo 'Refuse linked VM boot build path'; exit 1; }
	@mkdir -p .build/vm-boot
	@test "$$(cd .build/vm-boot && pwd -P)" = "$$(pwd -P)/.build/vm-boot" || { echo 'VM boot build escaped owned space'; exit 1; }
	cmake -S vm-boot -B .build/vm-boot -DCMAKE_BUILD_TYPE=Debug -DBUILD_TESTING=ON
	cmake --build .build/vm-boot --parallel 1
	ctest --test-dir .build/vm-boot --output-on-failure

.PHONY: native-boot-linux-check
native-boot-linux-check:
	sh vm-boot/linux-check.sh

# Optional controller reducer; this target contacts no guests or Docker.
.PHONY: check-history-native
check-history-native: native-build
	HISTORY_RUNTIME=cpp python3 -m unittest discover -s app -p 'test_*.py'

# Rust owns the host archive session; ARCHIVE_RUNTIME still selects guest code.
CARGO ?= cargo
PYTHON ?= python3
.PHONY: host-archive-build check-host-archive
host-archive-build:
	@test ! -L "$(DUCKLAB_ROOT)/host-archive" && test ! -L "$(DUCKLAB_ROOT)/.build" && test ! -L "$(DUCKLAB_ROOT)/.build/host-archive" || { echo 'Refuse linked Rust archive build ancestry'; exit 1; }
	@for directory in "$(DUCKLAB_ROOT)/host-archive" "$(DUCKLAB_ROOT)/.build/host-archive"; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || exit 1; \
	done
	CARGO_BUILD_JOBS=1 CARGO_TARGET_DIR="$(DUCKLAB_ROOT)/.build/host-archive" $(CARGO) build --release --locked --offline --manifest-path "$(DUCKLAB_ROOT)/host-archive/Cargo.toml"
check-host-archive: native-build host-archive-build
	PYTHON="$(PYTHON)" CARGO_BUILD_JOBS=1 CARGO_TARGET_DIR="$(DUCKLAB_ROOT)/.build/host-archive" $(CARGO) test --release --locked --offline --manifest-path "$(DUCKLAB_ROOT)/host-archive/Cargo.toml" -- --test-threads=1

check-controls: check-host-archive

# Explicit failed-before-launch management; candidates never authorize cleanup.
.PHONY: prepare-prelaunch finalize-prelaunch
prepare-prelaunch: native-build host-archive-build
	@test -n "$(SOURCE_ARCHIVE)" || { echo 'Set SOURCE_ARCHIVE to the preserved original source snapshot'; exit 1; }
	python3 scripts/production.py prepare-prelaunch "$(SOURCE_ARCHIVE)"
finalize-prelaunch: native-build host-archive-build
	@test -n "$(ARCHIVE)" || { echo 'Set ARCHIVE to the verified same-fixture archive, after make down'; exit 1; }
	python3 scripts/production.py finalize-prelaunch "$(ARCHIVE)"
