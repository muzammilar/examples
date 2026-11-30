# Compile the shared source into this example's own build directory.
CMAKE ?= cmake
override ORDER_REPORT_BUILD := .build/order-history-report
.PHONY: check-order-history-report guard-order-report-build
guard-order-report-build:
	@expected=$$(cd ../strimzi-jbod/order-history-report && pwd -P) && \
	  actual=$$(cd order-history-report && pwd -P) && test "$$actual" = "$$expected" || \
	  { echo 'Expected the tracked Kafka history reporter'; exit 1; }
	@test ! -L .build && test ! -L "$(ORDER_REPORT_BUILD)" || { echo 'Refuse linked report build ancestry'; exit 1; }
	@if test -d "$(ORDER_REPORT_BUILD)"; then \
	  links=$$(find "$(ORDER_REPORT_BUILD)" -type l -print -quit) || exit 1; \
	  test -z "$$links" || { echo 'Refuse linked report build contents'; exit 1; }; \
	fi
check-order-history-report: guard-order-report-build
	$(CMAKE) -S order-history-report -B "$(ORDER_REPORT_BUILD)" -DBUILD_TESTING=ON -DCMAKE_BUILD_TYPE=Release
	$(CMAKE) --build "$(ORDER_REPORT_BUILD)" --parallel 1
	ctest --test-dir "$(ORDER_REPORT_BUILD)" --output-on-failure
