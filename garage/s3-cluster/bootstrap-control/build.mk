override BOOTSTRAP_BUILD := .build/garage-bootstrap
.PHONY: guard-garage-bootstrap build-garage-bootstrap check-garage-bootstrap
guard-garage-bootstrap:
	@expected=$$(cd "$(BOOTSTRAP_REPO)" && pwd -P)/garage/s3-cluster/bootstrap-control; actual=$$(cd "$(BOOTSTRAP_SOURCE)" && pwd -P) && test "$$actual" = "$$expected" || { echo 'Unexpected Garage bootstrap source' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(BOOTSTRAP_BUILD)" || { echo 'Refuse linked bootstrap build ancestry' >&2; exit 1; }
	@for directory in "$(BOOTSTRAP_SOURCE)/" "$(BOOTSTRAP_BUILD)"; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo 'Refuse linked bootstrap inputs' >&2; exit 1; }; \
	done
build-garage-bootstrap: guard-garage-bootstrap
	$(CARGO) build --locked --jobs 1 --manifest-path "$(BOOTSTRAP_SOURCE)/Cargo.toml" --target-dir "$(BOOTSTRAP_BUILD)"
check-garage-bootstrap: build-garage-bootstrap
	$(CARGO) fmt --manifest-path "$(BOOTSTRAP_SOURCE)/Cargo.toml" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(BOOTSTRAP_SOURCE)/Cargo.toml" --target-dir "$(BOOTSTRAP_BUILD)"
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(BOOTSTRAP_SOURCE)/Cargo.toml" --target-dir "$(BOOTSTRAP_BUILD)" --all-targets -- -D warnings
	python3 "$(BOOTSTRAP_SOURCE)/tests/test_transport.py"

.PHONY: garage-bootstrap
garage-bootstrap: build-garage-bootstrap
	python3 "$(BOOTSTRAP_ENTRY)" --project "$$COMPOSE_PROJECT_NAME"
