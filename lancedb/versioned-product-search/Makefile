export PYTHONPATH := $(CURDIR)/scripts:$(CURDIR)/tests
SHELL := /bin/sh
MODE ?= cluster
ifeq ($(filter $(MODE),single cluster),)
$(error MODE must be single or cluster)
endif
RESULTS_DIR ?= results/production/$(MODE)
DOCUMENTS ?= 100000
QUERIES ?= 1000
SEED ?= 20261115
DURATION_SECONDS ?= 1800
UPDATE_BATCH ?= 10
NODE_DOWN_SECONDS ?= 45
ifeq ($(MODE),single)
URLS := http://writer:8080
SERVICES := writer
else
URLS := http://reader1:8080,http://reader2:8080,http://reader3:8080
SERVICES := writer reader1 reader2 reader3
endif
COMPOSE_FILE := $(CURDIR)/docker-compose.yml
COMPOSE_PROJECT_NAME := lancedb-versioned-product-search
export MODE RESULTS_DIR DOCUMENTS QUERIES SEED DURATION_SECONDS UPDATE_BATCH NODE_DOWN_SECONDS URLS COMPOSE_FILE COMPOSE_PROJECT_NAME
COMPOSE := docker compose --file "$(COMPOSE_FILE)" --project-name $(COMPOSE_PROJECT_NAME) --profile $(MODE)
CONTROL := python3 scripts/control.py
.NOTPARALLEL:
.PHONY: corpus build docker-up up test check-controls failover writer-crash reader-crash maintenance rolling-restart cold-reopen crash-reopen test-production benchmark status cli down docker-down
corpus:
	python3 scripts/corpus.py
build:
	python3 scripts/prepare_build.py
	$(COMPOSE) build tools inventory-workload
docker-up: corpus build
	$(CONTROL) preflight
	@mkdir -p "$(RESULTS_DIR)"
	$(COMPOSE) up -d --wait $(SERVICES)
up: build
	$(CONTROL) up
test: build check-controls
	$(CONTROL) test
check-controls:
	python3 -m unittest test_controls test_view_proofs
failover: writer-crash
writer-crash: build
	$(CONTROL) writer-crash
reader-crash: build
	$(CONTROL) reader-crash
maintenance: build
	$(CONTROL) maintenance
rolling-restart: build
	$(CONTROL) rolling-restart
cold-reopen: build
	$(CONTROL) cold-reopen
crash-reopen: build
	$(CONTROL) crash-reopen
test-production:
	$(MAKE) test
	$(MAKE) writer-crash
ifeq ($(MODE),cluster)
	$(MAKE) reader-crash
endif
	$(MAKE) maintenance
	$(MAKE) rolling-restart
	$(MAKE) cold-reopen
	$(MAKE) crash-reopen
	$(MAKE) test
benchmark: build
	$(CONTROL) benchmark
status:
	$(COMPOSE) ps --all
	$(CONTROL) state
cli:
	$(COMPOSE) run --rm --entrypoint /bin/sh tools
down:
	$(CONTROL) down
docker-down:
	$(CONTROL) docker-down

# Host-only read-only export oracle; no SDK/Docker build dependency for cleanup.
.PHONY: guard-view-audit build-view-audit check-view-audit
up test writer-crash reader-crash maintenance rolling-restart cold-reopen crash-reopen benchmark down docker-down check-controls: build-view-audit
guard-view-audit:
	@test ! -L .build && test ! -L .build/catalog-view-audit && test ! -L catalog-view-audit || { echo 'Refuse linked catalog verifier ancestry' >&2; exit 1; }
	@for directory in catalog-view-audit .build/catalog-view-audit; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo 'Refuse linked catalog verifier contents' >&2; exit 1; }; \
	done
build-view-audit: guard-view-audit
	cmake -S catalog-view-audit -B .build/catalog-view-audit -DCMAKE_BUILD_TYPE=Debug
	cmake --build .build/catalog-view-audit --parallel 1
check-view-audit: check-controls
