# Read-only host fixture identity

This opt-in C++ command observes the example's two VM containers and persistent
volumes through an explicitly selected local Docker Unix socket. It does not
replace the current Python mutation/registration/teardown callers: those still
use their existing transport. Guest Python and the VM boot draft remain unchanged.

From the repository root, build and run only local fake-Docker controls:

```sh
EXAMPLES_LOAD_DOTENV=0 nix develop --command make -C duckdb/zfs-recovery native-host-check
```

To inspect an existing fixture, run from this example's directory:

```sh
DUCKLAB_DOCKER_HOST=unix:///absolute/local/docker.sock make native-fixture-identity EVIDENCE=.build/host-control/fixture-UNIQUE
```

The evidence parent must exist, be canonical, and lie inside this example's
`.build/` or `results/`; linked parents and existing evidence are rejected. The
command uses a fresh auth-free Docker config, explicit `--host`/`--config`, and
scrubs Docker/Compose/AWS overrides. It invokes only `info`, `volume inspect`
and container `inspect`, each through bounded local process supervision.
No container, image, volume, guest or database mutation is performed.

The command compares observations before and after the read sequence:

- Docker daemon ID, Linux engine type and daemon storage root;
- exactly the named primary/standby local volumes, default driver/options,
  creation timestamps and expected mountpoints;
- both distinct VM container IDs with exact project/service/name/working-directory
  ownership, each mounting its own volume read/write at `/state`.

The returned `volumes` object retains the existing Python three-field shape
(`Name`, `CreatedAt`, `Mountpoint`) for eventual registration compatibility.
Daemon/container identity and endpoint are separate fields. Raw responses,
invocation/exit/capture evidence and `fixture-identity.json` are retained in the
fresh evidence directory. A failed observation never publishes a passing identity.

This is an identity snapshot, not proof of liveness, guest fencing, HA or safe
cleanup. It does not pin later Python/Make commands to this daemon. Replacing a
mutating caller's identity lookup requires review and transport binding end to
end. The local Docker check stopped at volume inspection because the fixture
was absent and published no identity proof. A positive check still requires an
active DuckDB/ZFS fixture.

Offline LLVM 22 controls pass against fake Docker, including daemon replacement,
wrong/duplicate volumes and mounts, foreign working-directory ownership, linked
evidence and preserved command captures. A separate retained-metadata control
returns exactly the old Python volume identity for the saved fixture registration.
Its container labels/mounts are reconstructed from declared Compose; that parity
check is not a historical fencing proof.
