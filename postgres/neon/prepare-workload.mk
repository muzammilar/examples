CARGO ?= cargo
override PREPARER_SOURCE := context-preparer
override PREPARER_LINK := ../../../greptimedb/single-node/context-preparer
override PREPARER_BUILD := .build/context-preparer

.PHONY: guard-prepare-rust prepare-rust check-prepare-rust
guard-prepare-rust:
	@test -L "$(PREPARER_SOURCE)" && test "$$(readlink "$(PREPARER_SOURCE)")" = "$(PREPARER_LINK)" && test "$$(readlink orders-workload)" = ../orders-workload || { echo 'Expected the tracked Neon source links' >&2; exit 1; }
	@root=$$(cd ../../.. && pwd -P) && source=$$(cd "$(PREPARER_SOURCE)" && pwd -P) && test "$$source" = "$$root/greptimedb/single-node/context-preparer" || { echo 'Context preparer source escaped the checkout' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(PREPARER_BUILD)" || { echo 'Refuse linked context preparer build ancestry' >&2; exit 1; }
	@for directory in "$(PREPARER_SOURCE)/" "$(PREPARER_BUILD)"; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo 'Refuse linked context preparer inputs' >&2; exit 1; }; \
	done
prepare-rust: guard-prepare-rust
	$(CARGO) run --locked --jobs 1 --manifest-path "$(PREPARER_SOURCE)/Cargo.toml" --target-dir "$(PREPARER_BUILD)" -- orders-workload
check-prepare-rust: guard-prepare-rust
	$(CARGO) fmt --manifest-path "$(PREPARER_SOURCE)/Cargo.toml" -- --check
	$(CARGO) test --locked --offline --jobs 1 --manifest-path "$(PREPARER_SOURCE)/Cargo.toml" --target-dir "$(PREPARER_BUILD)" --features archive
	$(CARGO) clippy --locked --offline --jobs 1 --manifest-path "$(PREPARER_SOURCE)/Cargo.toml" --target-dir "$(PREPARER_BUILD)" --features archive --all-targets -- -D warnings
	python3 ../tests/test_archive_routes.py

# Archive publication and retry are the existing source's archive feature.
.PHONY: archive-lifecycle-rust guard-archive-state
archive-lifecycle-rust: guard-prepare-rust
	$(CARGO) run --locked --jobs 1 --manifest-path "$(PREPARER_SOURCE)/Cargo.toml" --target-dir "$(PREPARER_BUILD)" --features archive --bin archive-lifecycle -- $(ARCHIVE_KIND) "$(ARCHIVE_PROJECT)"
guard-archive-state:
	@test ! -L results || { echo 'Results must be a real directory' >&2; exit 1; }
	@test ! -e results/.archive-pending && test ! -L results/.archive-pending || { echo 'Pending archive: resume with make archive-lifecycle-rust' >&2; exit 1; }
