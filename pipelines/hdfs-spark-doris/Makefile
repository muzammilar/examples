SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3
ORDER_COUNT ?= 1000000
CUSTOMER_COUNT ?= 10000
export ORDER_COUNT CUSTOMER_COUNT
.NOTPARALLEL:
.PHONY: check docker-up up test verify executor-failure datanode-failure test-production observe-repair benchmark resources status down docker-down
check:
	$(PYTHON) -m unittest discover -s tests
	docker compose --project-name hdfs-spark-doris config --quiet
	docker compose --project-name hdfs-spark-doris build oracle
docker-up up test verify executor-failure datanode-failure observe-repair benchmark resources down docker-down:
	$(PYTHON) scripts/lifecycle.py $@
test-production:
	$(MAKE) executor-failure
	$(MAKE) datanode-failure
	$(MAKE) verify
status:
	docker compose --project-name hdfs-spark-doris ps

.PHONY: report
report:
	$(PYTHON) scripts/curate.py

# Offline host decisions only; engine/oracle containers keep their existing tools.
CMAKE ?= cmake
.PHONY: guard-phase-evidence build-phase-evidence check-phase-evidence
report check docker-up test verify executor-failure datanode-failure observe-repair resources: build-phase-evidence
guard-phase-evidence:
	@test ! -L scripts && test ! -L phase-evidence && test ! -L .build && test ! -L .build/phase-evidence || { echo 'Refuse linked phase evidence ancestry' >&2; exit 1; }
	@for source in scripts/curate.py scripts/resource_report.py scripts/phase_evidence.py scripts/lifecycle.py scripts/topology.py scripts/failure.py; do test -f "$$source" && test ! -L "$$source" || { echo 'Expected local phase controller' >&2; exit 1; }; done
	@for directory in phase-evidence .build/phase-evidence; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo 'Refuse linked phase evidence files' >&2; exit 1; }; \
	done
build-phase-evidence: guard-phase-evidence
	$(CMAKE) -S phase-evidence -B .build/phase-evidence -DCMAKE_BUILD_TYPE=Release
	$(CMAKE) --build .build/phase-evidence --parallel 1
check-phase-evidence: build-phase-evidence
	$(PYTHON) -m unittest discover -s tests
