export PYTHONPATH := $(CURDIR)/scripts:$(CURDIR)/tests
SHELL := /bin/sh
COMPOSE_PROJECT_NAME ?= greptime-single
SERIES ?= 10000
POINTS ?= 100
LOGS ?= 1000000
CARGO ?= cargo
export COMPOSE_PROJECT_NAME SERIES POINTS LOGS
COMPOSE := docker compose
RUN := $(COMPOSE) run --rm client
CONTEXT_MANIFEST := context-preparer/Cargo.toml
CONTEXT_TARGET := .build/context-preparer
ARCHIVE_CONTROL = $(CARGO) run --locked --manifest-path "$(CONTEXT_MANIFEST)" --target-dir "$(CONTEXT_TARGET)" --features archive --bin archive-lifecycle --
.NOTPARALLEL:
.PHONY: docker-up up test benchmark status cli down docker-down prepare-rust check-prepare-rust guard-prepare-build archive-lifecycle-rust
.PHONY: guard-archive-state guard-results-owner check-results-owner-rust
docker-up: archive-lifecycle-rust
	$(MAKE) prepare-rust
	mkdir -p results
	$(COMPOSE) build client vlogs
	$(COMPOSE) up -d --wait greptime victoria vlogs
up test benchmark down: guard-archive-state
test benchmark docker-down: guard-results-owner
guard-archive-state:
	@test ! -L results || { echo 'Results must be a real directory'; exit 1; }
	@test ! -e results/.archive-pending && test ! -L results/.archive-pending || { echo 'Pending archive: resume with make archive-lifecycle-rust'; exit 1; }
guard-results-owner:
	@test ! -L results || { echo 'Results must be a real directory'; exit 1; }
	@for path in results/owner.json results/cleanup.json results/.archive-pending results/.owner.pending; do \
	  if [ -e "$$path" ] || [ -L "$$path" ]; then $(MAKE) check-results-owner-rust; exit $$?; fi; \
	done
check-results-owner-rust: guard-prepare-build
	$(ARCHIVE_CONTROL) --check-owner "$$COMPOSE_PROJECT_NAME"
guard-prepare-build:
	@test ! -L .build && test ! -L "$(CONTEXT_TARGET)" || { echo 'Build paths must be real directories'; exit 1; }
	@if [ -d "$(CONTEXT_TARGET)" ]; then \
	  links=$$(find "$(CONTEXT_TARGET)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Cargo target contains a linked path'; exit 1; }; \
	fi
prepare-rust: guard-prepare-build
	$(CARGO) run --locked --manifest-path "$(CONTEXT_MANIFEST)" --target-dir "$(CONTEXT_TARGET)"
archive-lifecycle-rust: guard-prepare-build
	$(ARCHIVE_CONTROL) "$$COMPOSE_PROJECT_NAME"
check-prepare-rust: guard-prepare-build
	$(CARGO) fmt --manifest-path "$(CONTEXT_MANIFEST)" -- --check
	$(CARGO) test --locked --offline --manifest-path "$(CONTEXT_MANIFEST)" --target-dir "$(CONTEXT_TARGET)" --features archive
	$(CARGO) clippy --locked --offline --manifest-path "$(CONTEXT_MANIFEST)" --target-dir "$(CONTEXT_TARGET)" --features archive --all-targets -- -D warnings
up:
	@daemon_id=$$(docker info --format '{{.ID}}') && test -n "$$daemon_id" || { echo 'Cannot identify the Docker daemon for seeding'; exit 1; }; \
	  $(RUN) seed "$$COMPOSE_PROJECT_NAME" "$$daemon_id"
test:
	python3 -c 'from pathlib import Path; import time; r=Path("results"); [(p.rename(p.with_name(p.stem+"-before-"+str(time.time_ns())+".json"))) for n in ("correctness.json", "recovery-history.json") if (p:=r/n).exists()]'
	$(RUN) verify
	python3 -c 'import json; from pathlib import Path; r=Path("results"); assert json.load(open(r/"correctness.json")); assert not list(r.glob("fault-*.jsonl")) or json.load(open(r/"recovery-history.json")), "missing fresh recovery reconciliation"'
benchmark:
	python3 -c 'from pathlib import Path; import time; p=Path("results/query-benchmark.json"); p.exists() and p.rename(p.with_name("query-benchmark-before-"+str(time.time_ns())+".json"))'
	$(RUN) benchmark
	python3 -c 'import json; d=json.load(open("results/query-benchmark.json")); assert len(d)==6 and all(v["requests"]==20 and v["request_errors"]==0 for v in d.values()), "incomplete benchmark results"'
status:
	$(COMPOSE) ps
cli:
	$(COMPOSE) exec greptime curl -fsS --get --data-urlencode 'sql=SHOW TABLES' http://localhost:4000/v1/sql
down:
	@daemon_id=$$(docker info --format '{{.ID}}') && test -n "$$daemon_id" || { echo 'Cannot identify the Docker daemon for cleanup'; exit 1; }; \
	  $(RUN) drop "$$COMPOSE_PROJECT_NAME" "$$daemon_id"
docker-down:
	$(COMPOSE) --profile tools down --volumes --remove-orphans
	@for image in '$(COMPOSE_PROJECT_NAME)-client:dev' '$(COMPOSE_PROJECT_NAME)-vlogs:dev'; do if docker image inspect "$$image" >/dev/null 2>&1; then docker image rm "$$image"; fi; done

# Local build context is generated from the tracked source link.
clean-build:
	rm -rf .build
