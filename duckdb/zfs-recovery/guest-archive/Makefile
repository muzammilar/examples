# Opt-in host controls only; no guest installation or active lifecycle changes.
CMAKE ?= cmake
override BUILD := ../.build/guest-archive
.PHONY: check build guard
.NOTPARALLEL:
guard:
	@test ! -L ../.build && test ! -L "$(BUILD)" || { echo 'Refuse linked guest archive build path'; exit 1; }
	@if test -d "$(BUILD)"; then test -z "$$(find "$(BUILD)" -type l -print -quit)" || { echo 'Refuse linked build contents'; exit 1; }; fi
	@mkdir -p "$(BUILD)"
	@test "$$(cd "$(BUILD)" && pwd -P)" = "$$(cd .. && pwd -P)/.build/guest-archive" || { echo 'Build escaped owned space'; exit 1; }
build: guard
	$(CMAKE) -S . -B "$(BUILD)" -DBUILD_TESTING=ON $(CMAKE_ARGS)
	$(CMAKE) --build "$(BUILD)" --parallel 1
check: build
	ctest --test-dir "$(BUILD)" --output-on-failure
