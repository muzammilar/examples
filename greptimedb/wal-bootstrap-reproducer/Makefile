export PYTHONPATH := $(CURDIR)/scripts:$(CURDIR)/tests
SHELL := /bin/sh
ROWS ?= 100
CONTROL ?= 0
WAL_CONTROLLER ?= rust
WAL_PROJECT ?= greptime-wal-bootstrap
WAL_DOCKER_HOST ?= unix:///var/run/docker.sock
WAL_DOCKER_CONFIG ?=
CARGO ?= cargo
export ROWS CONTROL
.DEFAULT_GOAL := docker-up
.NOTPARALLEL:
.PHONY: docker-up up test reproduce repair bootstrap-check status down docker-down

WAL_MANIFEST := controller/Cargo.toml
override WAL_TARGET := .build/wal-controller
.PHONY: guard-controller-build build-controller check-controller
guard-controller-build:
	@test ! -L .build && test ! -L "$(WAL_TARGET)" || { echo 'Controller build paths must be real directories'; exit 1; }
	@if [ -d "$(WAL_TARGET)" ]; then \
	  links=$$(find "$(WAL_TARGET)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Controller build contains a linked path'; exit 1; }; \
	fi
build-controller: guard-controller-build
	$(CARGO) build --locked --jobs 1 --manifest-path "$(WAL_MANIFEST)" --target-dir "$(WAL_TARGET)"
check-controller: guard-controller-build
	$(CARGO) fmt --manifest-path "$(WAL_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(WAL_MANIFEST)" --target-dir "$(WAL_TARGET)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(WAL_MANIFEST)" --target-dir "$(WAL_TARGET)" --all-targets -- -D warnings

ifeq ($(WAL_CONTROLLER),rust)
export WAL_PROJECT WAL_DOCKER_HOST WAL_DOCKER_CONFIG
docker-up: WAL_ACTION = infrastructure
up: WAL_ACTION = seed
test: WAL_ACTION = test
reproduce: WAL_ACTION = restart
repair: WAL_ACTION = repair
bootstrap-check: WAL_ACTION = guard
status: WAL_ACTION = status
down: WAL_ACTION = down
docker-down: WAL_ACTION = docker-down
docker-up up test reproduce repair bootstrap-check status down docker-down: build-controller
	"$(WAL_TARGET)/debug/greptime-wal-controller" "$(WAL_ACTION)"
else ifeq ($(WAL_CONTROLLER),python)
override WAL_PROJECT := greptime-wal-bootstrap
export WAL_PROJECT
docker-up:
	python3 scripts/control.py infrastructure
up:
	python3 scripts/control.py seed
test:
	docker compose run --rm -T wal-workload verify
reproduce:
	python3 scripts/control.py restart
repair:
	docker compose run --rm -T wal-workload repair
	$(MAKE) test
bootstrap-check:
	python3 scripts/control.py guard
status:
	docker compose ps
down:
	docker compose stop front data meta
docker-down:
	docker compose --profile tools down --volumes --remove-orphans
	@if docker image inspect greptime-wal-bootstrap-workload:dev >/dev/null 2>&1; then docker image rm greptime-wal-bootstrap-workload:dev; fi
else
$(error WAL_CONTROLLER must be python or rust)
endif
