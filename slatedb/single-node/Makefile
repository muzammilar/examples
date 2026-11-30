SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
CMAKE ?= cmake
BUILD := .build/deployment-controller
.NOTPARALLEL:
.PHONY: docker-up up test down docker-down status project controller check
docker-up up test down docker-down status project: controller
	$(BUILD)/slatedb-controller $@
controller:
	sh deployment-controller/scripts/build-guard.sh "$(abspath $(BUILD))"
	$(CMAKE) -S deployment-controller -B $(BUILD) -DBUILD_TESTING=ON
	$(CMAKE) --build $(BUILD) -j2
check: controller
	clang-format --dry-run --Werror deployment-controller/src/*.cpp deployment-controller/src/*.hpp deployment-controller/tests/*.cpp
	ctest --test-dir $(BUILD) --output-on-failure
