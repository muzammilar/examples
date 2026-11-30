# StarRocks build-context preparation

Each deployment exposes this tracked source through `context-preparer/` and
runs `make prepare-rust` from its own directory. Cargo artifacts and prepared
inputs stay in that deployment's ignored `.build/`; this source directory has
no generated state. The CLI accepts `mutable-orders` and, for the two Compose
examples, `docker`. Existing lifecycle and archive controllers remain separate.

The implementation follows the existing Greptime helper's narrow hard-link/copy
and previous-generation publication pattern without changing or generalizing its
telemetry-specific crate. `make check-prepare-rust` tests the local package.
