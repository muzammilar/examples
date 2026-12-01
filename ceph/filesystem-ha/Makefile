SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
COMPOSE := docker compose --project-name ceph-filesystem-ha
export COMPOSE_PROJECT_NAME := ceph-filesystem-ha
PYTHON ?= python3
KERNEL_CLIENT ?= 0
.NOTPARALLEL:
.PHONY: build-guests docker-up status
build-guests:
	@test "$$(docker info --format '{{.Architecture}}')" = aarch64 || { echo "ARM64 Docker engine required"; exit 1; }
	$(PYTHON) scripts/prepare_build.py
	$(COMPOSE) build guests
docker-up: build-guests
	$(PYTHON) scripts/preflight.py
	mkdir -p results .build/files-workload
	$(COMPOSE) up -d guests
	$(COMPOSE) run --rm control /opt/lab/native/guest.py ready
status:
	$(COMPOSE) ps
	$(COMPOSE) run --rm control /opt/lab/native/guest.py ssh 0 'ceph -s'

.PHONY: build-workload up
build-workload:
	docker build -f files-workload/Dockerfile --target artifact --output type=local,dest=.build/files-workload .
up: build-workload
	$(PYTHON) scripts/guard.py
	$(COMPOSE) run --rm control /opt/lab/native/bootstrap.py
	$(COMPOSE) run --rm control /opt/lab/native/workload.py install
	@if [ "$(KERNEL_CLIENT)" = 1 ]; then $(MAKE) kernel-up; fi

FILES ?= 128
FAILURE_PAYLOAD_BYTES ?= 65536
export FAILURE_PAYLOAD_BYTES
PAYLOAD_BYTES ?= 262144
export FILES PAYLOAD_BYTES
.PHONY: test verify
test:
	$(PYTHON) scripts/test.py baseline
	@if [ "$(KERNEL_CLIENT)" = 1 ]; then $(MAKE) kernel-test; fi
verify:
	$(PYTHON) scripts/test.py verify

.PHONY: failover test-production
failover:
	$(PYTHON) scripts/failover.py
test-production:
	$(MAKE) verify
	$(MAKE) failover
	$(MAKE) guest-failure
	$(MAKE) disk-failure
	@if [ "$(KERNEL_CLIENT)" = 1 ]; then $(MAKE) kernel-test-production; fi
	$(MAKE) verify

.PHONY: resources down docker-down
resources:
	$(PYTHON) scripts/resources.py
down:
	$(PYTHON) scripts/cleanup.py down
docker-down:
	$(PYTHON) scripts/cleanup.py docker-down

.PHONY: unit-test
unit-test: build-recovery-report build-backup-report build-resource-observer
	$(PYTHON) -m unittest discover -s tests -v

.PHONY: recover-keyrings
recover-keyrings:
	$(PYTHON) scripts/recover_keyrings.py

.PHONY: cli
cli:
	$(COMPOSE) exec guests ssh -F /dev/null -o IdentitiesOnly=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -i /state/id_ed25519 -p 2221 -t root@127.0.0.1

.PHONY: build-kernel kernel-up kernel-test kernel-verify
build-kernel:
	$(PYTHON) projects/kernel-client/prepare.py
	docker build -f projects/kernel-client/Dockerfile --target artifact --output type=local,dest=.build/kernel-workload-artifact .
kernel-up: build-kernel
	$(PYTHON) projects/kernel-client/control.py up
kernel-test:
	$(PYTHON) projects/kernel-client/control.py test
kernel-verify:
	$(PYTHON) projects/kernel-client/control.py verify

.PHONY: kernel-compare
kernel-compare:
	$(PYTHON) projects/kernel-client/compare.py

.PHONY: kernel-reopen
kernel-reopen:
	$(PYTHON) projects/kernel-client/control.py reopen

.PHONY: kernel-mds-failure
kernel-mds-failure:
	$(PYTHON) projects/kernel-client/mds_failure.py

.PHONY: kernel-test-production
kernel-test-production:
	$(MAKE) kernel-verify
	$(MAKE) kernel-mds-failure
	$(MAKE) kernel-verify

.PHONY: guest-failure disk-failure
guest-failure:
	$(PYTHON) scripts/guest_failure.py process
disk-failure:
	$(PYTHON) scripts/guest_failure.py disk

.PHONY: backup restore
backup: build-backup-report build-recovery-report
	$(PYTHON) scripts/backup.py create
restore: build-backup-report build-recovery-report
	@test -n "$(BACKUP_MANIFEST)" || { echo 'Set BACKUP_MANIFEST=results/backups/<id>/manifest.json'; exit 1; }
	BACKUP_MANIFEST="$(BACKUP_MANIFEST)" $(PYTHON) scripts/backup.py restore

# Host archive preflight and read-only report publication.
CMAKE ?= cmake
override BACKUP_REPORT_BUILD := .build/backup-report
BACKUP_CREATE ?=
BACKUP_RESTORE ?=
BACKUP_REPORT_OUTPUT ?=
.PHONY: guard-backup-report-build build-backup-report check-backup-report report-backup
guard-backup-report-build:
	@test ! -L scripts && test ! -L scripts/backup-report && test ! -L .build && test ! -L "$(BACKUP_REPORT_BUILD)" || { echo 'Refuse linked backup-report paths'; exit 1; }
	@for folder in scripts/backup-report "$(BACKUP_REPORT_BUILD)"; do \
	  if test -d "$$folder"; then \
	    links=$$(find "$$folder" -type l -print -quit) || exit 1; \
	    test -z "$$links" || { echo 'Refuse linked backup-report inputs'; exit 1; }; \
	  fi; \
	done
build-backup-report: guard-backup-report-build
	$(CMAKE) -S scripts/backup-report -B "$(BACKUP_REPORT_BUILD)" -DBUILD_TESTING=ON
	$(CMAKE) --build "$(BACKUP_REPORT_BUILD)" --parallel 1
check-backup-report: build-backup-report build-recovery-report
	ctest --test-dir "$(BACKUP_REPORT_BUILD)" --output-on-failure
	$(PYTHON) -m unittest discover -s tests -p 'test_backup*.py' -v
report-backup: build-backup-report build-recovery-report
	@test -n "$(BACKUP_MANIFEST)" && test -n "$(BACKUP_CREATE)" && test -n "$(BACKUP_RESTORE)" || { echo 'Set BACKUP_MANIFEST, BACKUP_CREATE and BACKUP_RESTORE'; exit 1; }
	$(PYTHON) scripts/backup_report.py "$(BACKUP_MANIFEST)" "$(BACKUP_CREATE)" "$(BACKUP_RESTORE)" $(if $(BACKUP_REPORT_OUTPUT),--output "$(BACKUP_REPORT_OUTPUT)",)

# Shared offline resource reducer and complete base fault report.
override RECOVERY_REPORT_BUILD := .build/recovery-report
REPORT_CASE ?=
REPORT_RESOURCE ?=
REPORT_NATIVE ?=
REPORT_OUTPUT ?=
.PHONY: guard-recovery-report-build build-recovery-report check-recovery-report resource-report report-fault
guard-recovery-report-build:
	@test ! -L .build && test ! -L "$(RECOVERY_REPORT_BUILD)" || { echo 'Refuse linked recovery-report build ancestry'; exit 1; }
	@test ! -L scripts && test ! -L scripts/recovery-report || { echo 'Refuse linked recovery-report source ancestry'; exit 1; }
	@links=$$(find scripts/recovery-report -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked recovery-report source contents'; exit 1; }
	@if test -d "$(RECOVERY_REPORT_BUILD)"; then \
	  links=$$(find "$(RECOVERY_REPORT_BUILD)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked recovery-report build contents'; exit 1; }; \
	fi
build-recovery-report: guard-recovery-report-build
	$(CMAKE) -S scripts/recovery-report -B "$(RECOVERY_REPORT_BUILD)"
	$(CMAKE) --build "$(RECOVERY_REPORT_BUILD)" --parallel 1
check-recovery-report: build-recovery-report
	$(PYTHON) -m unittest discover -s tests -p test_recovery_report.py -v
.PHONY: check-placement
check-placement: build-recovery-report
	$(PYTHON) -m unittest discover -s tests -p test_placement.py -v
resource-report: build-recovery-report
	@test -n "$(REPORT_RESOURCE)" || { echo 'Set REPORT_RESOURCE'; exit 1; }
	$(PYTHON) scripts/resource_report.py "$(REPORT_RESOURCE)"
report-fault: build-recovery-report
	@test -n "$(REPORT_CASE)" && test -n "$(REPORT_RESOURCE)" && test -n "$(REPORT_NATIVE)" || { echo 'Set REPORT_CASE, REPORT_RESOURCE and REPORT_NATIVE'; exit 1; }
	$(PYTHON) scripts/report.py "$(REPORT_CASE)" "$(REPORT_RESOURCE)" "$(REPORT_NATIVE)" $(if $(REPORT_OUTPUT),--output "$(REPORT_OUTPUT)",)

export KERNEL_REPORT_CASE KERNEL_REPORT_BEFORE KERNEL_REPORT_AFTER KERNEL_REPORT_OBSERVER
export KERNEL_REPORT_MOUNTS KERNEL_REPORT_REMOUNT KERNEL_REPORT_NAMESPACE KERNEL_REPORT_OUTPUT
.PHONY: report-kernel-comparison report-kernel-recovery
report-kernel-comparison: build-recovery-report
	@set -- comparison "$${KERNEL_REPORT_CASE:?}" "$${KERNEL_REPORT_BEFORE:?}" "$${KERNEL_REPORT_AFTER:?}" \
	  "$${KERNEL_REPORT_OBSERVER:?}" "$${KERNEL_REPORT_MOUNTS:?}" "$${KERNEL_REPORT_REMOUNT:?}"; \
	  if test -n "$${KERNEL_REPORT_OUTPUT:-}"; then set -- "$$@" --output "$$KERNEL_REPORT_OUTPUT"; fi; \
	  $(PYTHON) projects/kernel-client/report.py "$$@"
report-kernel-recovery: build-recovery-report
	@set -- recovery "$${KERNEL_REPORT_CASE:?}" "$${KERNEL_REPORT_BEFORE:?}" "$${KERNEL_REPORT_AFTER:?}" \
	  "$${KERNEL_REPORT_OBSERVER:?}" "$${KERNEL_REPORT_NAMESPACE:?}"; \
	  if test -n "$${KERNEL_REPORT_OUTPUT:-}"; then set -- "$$@" --output "$$KERNEL_REPORT_OUTPUT"; fi; \
	  $(PYTHON) projects/kernel-client/report.py "$$@"

# The host witness oracle must be current before these existing lifecycle callers.
test verify failover guest-failure disk-failure down recover-keyrings kernel-up kernel-test kernel-verify kernel-reopen kernel-compare kernel-mds-failure: build-recovery-report
.PHONY: check-history
check-history: build-recovery-report
	$(PYTHON) -m unittest discover -s tests -p test_history.py -v

# Optional host observation; this example owns the binary and all captured state.
CARGO ?= cargo
override OBSERVER_ROOT := $(shell pwd -P)
override OBSERVER_SOURCE := scripts/resource-observer
override OBSERVER_BUILD := .build/resource-observer
OBSERVE_TARGET ?= verify
.PHONY: guard-resource-observer build-resource-observer check-resource-observer observe
guard-resource-observer:
	@test ! -L scripts && test "$$(readlink "$(OBSERVER_SOURCE)")" = '../../../observability/greptime-victoria/single-node/scripts/resource-observer' || { echo 'Expected the tracked CephFS observer link' >&2; exit 1; }
	@source=$$(cd "$(OBSERVER_SOURCE)" && pwd -P) && test "$$source" = "$$(cd ../.. && pwd -P)/observability/greptime-victoria/single-node/scripts/resource-observer" || { echo 'Observer source escaped the checkout' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(OBSERVER_BUILD)" || { echo 'Refuse linked observer build ancestry' >&2; exit 1; }
	@for directory in "$(OBSERVER_SOURCE)/" "$(OBSERVER_BUILD)"; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo 'Refuse linked observer source/build contents' >&2; exit 1; }; \
	done
build-resource-observer: guard-resource-observer
	$(CARGO) build --locked --jobs 1 --manifest-path "$(OBSERVER_SOURCE)/Cargo.toml" --target-dir "$(OBSERVER_BUILD)"
check-resource-observer: build-resource-observer build-recovery-report
	$(CARGO) fmt --manifest-path "$(OBSERVER_SOURCE)/Cargo.toml" -- --check
	$(CARGO) clippy --locked --jobs 1 --all-targets --manifest-path "$(OBSERVER_SOURCE)/Cargo.toml" --target-dir "$(OBSERVER_BUILD)" -- -D warnings
	$(CARGO) test --locked --jobs 1 --manifest-path "$(OBSERVER_SOURCE)/Cargo.toml" --target-dir "$(OBSERVER_BUILD)"
	$(PYTHON) -m unittest discover -s tests -p 'test_resource_observer.py' -v
	$(PYTHON) -m unittest discover -s tests -p 'test_native_resource_windows.py' -v
observe: build-resource-observer build-recovery-report
	"$(OBSERVER_BUILD)/debug/comparison-resource-observer" --cephfs "$(OBSERVER_ROOT)" -- "$(OBSERVE_TARGET)"
