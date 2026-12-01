SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
PYTHON ?= python3
ORDER_COUNT ?= 1000000
CUSTOMER_COUNT ?= 10000
INSERT_RATE ?= 10000
export ORDER_COUNT CUSTOMER_COUNT INSERT_RATE
.NOTPARALLEL:
.PHONY: check docker-up up test verify publication-failure compaction-failure test-production report status down docker-down
check:
	$(PYTHON) -m unittest discover -s tests
	$(PYTHON) scripts/render_sql.py
	docker compose --profile tools config --quiet
docker-up up test verify publication-failure compaction-failure down docker-down:
	$(PYTHON) scripts/lifecycle.py $@
test-production:
	$(MAKE) publication-failure
	$(MAKE) compaction-failure
	$(MAKE) verify
status:
	docker compose ps --all
report:
	$(PYTHON) scripts/curate.py

# Report-only native tool; engine, transport and guest verifiers are unchanged.
CMAKE ?= cmake
.PHONY: guard-report-evidence build-report-evidence check-report-evidence
check report: build-report-evidence
guard-report-evidence:
	@test ! -L scripts && test ! -L report-evidence && test ! -L .build && test ! -L .build/report-evidence || { echo 'Refuse linked report ancestry' >&2; exit 1; }
	@for source in scripts/curate.py scripts/resource_report.py scripts/report_evidence.py; do test -f "$$source" && test ! -L "$$source" || exit 1; done
	@for directory in report-evidence .build/report-evidence; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || exit 1; \
	done
build-report-evidence: guard-report-evidence
	$(CMAKE) -S report-evidence -B .build/report-evidence -DCMAKE_BUILD_TYPE=Release
	$(CMAKE) --build .build/report-evidence --parallel 1
check-report-evidence: build-report-evidence
	PYTHONPATH=scripts $(PYTHON) -m unittest discover -s tests -p test_report_evidence.py
