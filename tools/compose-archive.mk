# Include from a Compose example two directories below the checkout root.
override ARCHIVE_SOURCE := lifecycle-archive
override ARCHIVE_LINK := ../../greptimedb/single-node/context-preparer
override ARCHIVE_BUILD := .build/lifecycle-archive
ARCHIVE_CARGO = $(CARGO) $(1) --locked --jobs 1 --manifest-path "$(ARCHIVE_SOURCE)/Cargo.toml" --target-dir "$(ARCHIVE_BUILD)" --features archive

.PHONY: guard-archive-build guard-archive-state archive-completed-lifecycle check-lifecycle-archive
guard-archive-build:
	@test -L "$(ARCHIVE_SOURCE)" && test "$$(readlink "$(ARCHIVE_SOURCE)")" = "$(ARCHIVE_LINK)" || { echo 'Expected the tracked lifecycle archive source link' >&2; exit 1; }
	@root=$$(cd ../.. && pwd -P) && source=$$(cd "$(ARCHIVE_SOURCE)" && pwd -P) && test "$$source" = "$$root/greptimedb/single-node/context-preparer" || { echo 'Lifecycle archive source escaped the checkout' >&2; exit 1; }
	@test ! -L .build && test ! -L "$(ARCHIVE_BUILD)" || { echo 'Refuse linked lifecycle archive build ancestry' >&2; exit 1; }
	@for directory in "$(ARCHIVE_SOURCE)/" "$(ARCHIVE_BUILD)"; do \
	  test ! -d "$$directory" || { links=$$(find "$$directory" -type l -print -quit) && test -z "$$links"; } || { echo 'Refuse linked lifecycle archive inputs' >&2; exit 1; }; \
	done
archive-completed-lifecycle: guard-archive-build
	$(call ARCHIVE_CARGO,run) --bin archive-lifecycle -- "$$COMPOSE_PROJECT_NAME"
check-lifecycle-archive: guard-archive-build
	$(call ARCHIVE_CARGO,test) --offline --test archive_lifecycle

up test benchmark down docker-down: guard-archive-state
guard-archive-state:
	@test ! -L results || { echo 'Expected an unlinked results directory' >&2; exit 1; }
	@test ! -e results/.archive-pending && test ! -L results/.archive-pending || { echo 'Resume the pending evidence archive with make archive-completed-lifecycle' >&2; exit 1; }
