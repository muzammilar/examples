# Native controller migration

The host controller delegates archived body and operation-history checks to the
C++20 checker in `recovery-audit/`. Guest workloads, live fault injection and
VM lifecycle orchestration still have Python entry points. Archive replay alone
cannot authorize teardown. Fixture ownership, fencing, failure preservation and
acknowledged-data reconciliation still apply.

## Offline entry points

From the repository root, use the pinned LLVM 22 development shell:

```sh
EXAMPLES_LOAD_DOTENV=0 nix develop --command make -C duckdb/zfs-recovery native-check
EXAMPLES_LOAD_DOTENV=0 nix develop --command make -C duckdb/zfs-recovery native-host-check
```

The first target builds and tests the archive/history checker. The second builds
and tests local process supervision and fixture identity controls. These checks
exercise local controls and do not establish a fresh database recovery result.
Generated builds live in ignored `.build/` directories and can be rebuilt.

From the example directory, replay a retained archive through the actual host
controller with `make native-replay ARCHIVE=results/<run>/archive-verification-<id>`.
The controller verifies the compiled source identity and requires a bounded,
successful native response with the exact replay contract. Inputs and failed
historical results remain preserved.

## Host observations and remaining work

The opt-in `host-control/` executable observes fixture ownership through an
explicit local Docker Unix socket. Its commands, evidence requirements and
limitations are documented in [the host control guide](../host-control/README.md).
The Make entry point is `native-fixture-identity`. It requires an existing owned
fixture and a fresh evidence directory.

Live integration and guest execution require their own validation. See the
[parent README](../README.md) and curated reports for executed recovery results
and remaining gaps. Native source migration and offline replay do not establish
new performance measurements or a live native-controller recovery pass.
