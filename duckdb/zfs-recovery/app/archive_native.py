"""Opt-in clone export with an already verified, caller-pinned guest runtime."""

import hashlib
import json
import math
import os
from pathlib import Path
import re
import shlex
import uuid

import lab
import history


SOURCE_NAMES = {
    "guest-archive/" + name
    for name in ("CMakeLists.txt", "archive.cpp", "archive.hpp", "main.cpp")
}


def runtime_pins(runtime):
    """The caller verifies the complete installed closure once per run/boot."""
    runtime = json.loads(json.dumps(runtime, allow_nan=False))
    manifest = runtime["manifest"]
    boot = runtime["guest_boot_id"]
    helper = manifest["helper_store_path"]
    if (
        str(uuid.UUID(boot)) != boot
        or manifest["schema_version"] != 1
        or manifest["stage"] != "optional-guest-archive-runtime"
        or manifest["activation"] != "none"
        or manifest["platform"] != "aarch64-linux"
        or manifest["duckdb_version"] != lab.duckdb.__version__
        or not re.fullmatch(
            r"/nix/store/[a-z0-9]{32}-ducklab-guest-archive-[a-zA-Z0-9.+_-]+", helper
        )
        or manifest["executable"] != helper + "/bin/ducklab-archive"
        or len(manifest["runtime_closure"]) != 7
        or len(set(manifest["runtime_closure"])) != 7
        or helper not in manifest["runtime_closure"]
        or any(
            not re.fullmatch(r"/nix/store/[a-z0-9]{32}-[a-zA-Z0-9.+_-]+", path)
            for path in manifest["runtime_closure"]
        )
        or set(manifest["source_sha256"]) != SOURCE_NAMES
        or any(
            not re.fullmatch(r"[0-9a-f]{64}", value)
            for value in [
                manifest["binary_sha256"],
                manifest["libduckdb_sha256"],
                manifest["runtime_tar_sha256"],
                *manifest["source_sha256"].values(),
            ]
        )
    ):
        raise ValueError("invalid caller-pinned native runtime")
    return runtime


def fence_command(runtime):
    return (
        'test "$(cat /proc/sys/kernel/random/boot_id)" = '
        + shlex.quote(runtime["guest_boot_id"])
        + "\n"
        'test "$(systemctl show ducklab.service -p MainPID --value)" = 0\n'
        'test "$(systemctl is-active ducklab.service || true)" = inactive\n'
    )


def root_command(runtime, command):
    # Guard and mutation share one SSH session, so a reboot cannot reconnect
    # between the check and the operation.
    return lab.ssh("primary", fence_command(runtime) + command)


def guard(runtime, helper=None):
    manifest = runtime["manifest"]
    executable = manifest["executable"]
    library = manifest["helper_store_path"] + "/lib/libduckdb.so"
    command = []
    for path, digest in (
        (executable, manifest["binary_sha256"]),
        (library, manifest["libduckdb_sha256"]),
    ):
        quoted = shlex.quote(path)
        command += [
            f"test -f {quoted}",
            f"test ! -L {quoted}",
            f'test "$(realpath -e {quoted})" = {quoted}',
            f'test "$(stat -c %u {quoted})" = 0',
            f'test "$(sha256sum {quoted} | cut -d " " -f 1)" = {shlex.quote(digest)}',
        ]
    if helper:
        directory = shlex.quote(str(Path(helper).parent))
        quoted = shlex.quote(helper)
        command += [
            f'test "$(stat -c %u {directory})" = 0',
            f'test "$(stat -c %a {directory})" = 755',
            f"test -L {quoted}",
            f'test "$(readlink {quoted})" = {shlex.quote(executable)}',
        ]
    root_command(runtime, "; ".join(command))


def receipt(value, mode, tables, manifest):
    if (
        value["mode"] != mode
        or value["source_sha256"] != manifest["source_sha256"]
        or value["duckdb_version"] != manifest["duckdb_version"]
        or not isinstance(value["tables"], list)
        or len(value["tables"]) != len(tables)
        or set(value["tables"]) != set(tables)
        or any(
            type(value[name]) is not int or value[name] < 0
            for name in ("wall_ns", "peak_rss_bytes")
        )
        or any(
            type(value[name]) not in (float, int)
            or not math.isfinite(value[name])
            or value[name] < 0
            for name in ("user_cpu_seconds", "system_cpu_seconds")
        )
        or not isinstance(value["native_process_io"], str)
        or not value["native_process_io"]
        or not isinstance(value["scope"], str)
    ):
        raise RuntimeError(
            "native guest receipt differs from the pinned source/inventory"
        )


def readback(runtime, output, tables):
    """Bracket SCP with exact regular-file ownership, names and byte digests."""
    paths = [output + "/" + table + ".csv" for table in tables]
    command = [
        f"test -d {output}",
        f'test "$(realpath -e {output})" = {output}',
        f'test "$(stat -c %U {output})" = lab',
        f'test "$(stat -c %a {output})" = 700',
        f'if test -e {output}/.spill || test -L {output}/.spill; then test -d {output}/.spill; test ! -L {output}/.spill; test "$(stat -c %U {output}/.spill)" = lab; test "$(stat -c %a {output}/.spill)" = 700; fi',
        f'find {output} -mindepth 1 -maxdepth 1 -printf "ENTRY %f\\0"',
    ]
    for path in paths:
        command += [
            f"test -f {path}",
            f"test ! -L {path}",
            f'test "$(stat -c %U {path})" = lab',
            f'test "$(stat -c %a {path})" = 600',
            f"sha256sum --zero {path}",
        ]
    raw = root_command(runtime, "; ".join(command))
    if raw and not raw.endswith("\0"):
        raise RuntimeError("torn native output inventory")
    result = raw.split("\0")[:-1] if raw else []
    entries, digests = set(), {}
    for line in result:
        if line.startswith("ENTRY "):
            entries.add(line[6:])
        else:
            digest, path = line.split("  ", 1)
            if path not in paths or not re.fullmatch(r"[0-9a-f]{64}", digest):
                raise RuntimeError("unexpected native CSV readback")
            digests[path] = digest
    if entries - {".spill"} != {table + ".csv" for table in tables} or set(
        digests
    ) != set(paths):
        raise RuntimeError("unexpected native export output inventory")
    return digests


def clone_exports(root, dataset, tables, runtime, *, job, transfer):
    runtime = runtime_pins(runtime)
    if (
        not re.fullmatch(r"ducklab/(data|retained-data-[0-9a-f]{32})", dataset)
        or len(set(tables)) != len(tables)
        or any(not re.fullmatch(r"events|live_[0-9a-f]{32}", table) for table in tables)
    ):
        raise ValueError("unexpected native archive dataset or tables")
    manifest = runtime["manifest"]
    guard(runtime)
    token = uuid.uuid4().hex
    snapshot, clone = dataset + "@verify-" + token, "ducklab/verify-" + token
    mount = "/srv/ducklab/verify-" + token
    database, output = mount + "/events.duckdb", "/tmp/ducklab-export-" + token
    helper_directory = "/tmp/ducklab-archive-" + token
    helper = helper_directory + "/ducklab-archive"
    local_output = root / token
    local_output.mkdir()
    history.save(root / ("native-runtime-" + token + ".json"), runtime)
    root_command(
        runtime,
        f'mkdir -m 0755 {helper_directory}; ln -s {manifest["executable"]} {helper}',
    )
    root_command(
        runtime,
        f"zfs snapshot {snapshot}; zfs clone -o readonly=off {snapshot} {clone}",
    )
    # Never recurse: only this newly created ZFS clone and its DB/WAL change owner.
    root_command(
        runtime,
        f'''test "$(zfs get -H -o value origin {clone})" = {snapshot}
test "$(zfs get -H -o value mountpoint {clone})" = {mount}
test "$(findmnt -n -o SOURCE -T {mount})" = {clone}
test "$(findmnt -n -o FSTYPE -T {mount})" = zfs
test "$(realpath -e {mount})" = {mount}
paths=({mount} {database})
test -f {database}
test ! -L {database}
if test -e {database}.wal || test -L {database}.wal; then
  test -f {database}.wal
  test ! -L {database}.wal
  paths+=({database}.wal)
fi
for file in "${{paths[@]:1}}"; do
  test "$(findmnt -n -o SOURCE -T "$file")" = {clone}
  test "$(stat -c %h "$file")" = 1
done
chown lab:lab "${{paths[@]}}"
chmod 0700 {mount}
chmod 0600 "${{paths[@]:1}}"''',
    )
    guard(runtime, helper)
    recovered = job(
        root,
        token,
        "recover",
        [helper, "recover", database, output],
        as_lab=True,
        guest_boot_id=runtime["guest_boot_id"],
    )
    receipt(recovered, "recover", tables, manifest)
    guard(runtime, helper)
    root_command(
        runtime,
        f'zfs set readonly=on {clone}; test "$(zfs get -H -o value readonly {clone})" = on',
    )
    exported = job(
        root,
        token,
        "export",
        [helper, "export", database, output, *tables],
        as_lab=True,
        guest_boot_id=runtime["guest_boot_id"],
        readonly_clone=clone,
    )
    receipt(exported, "export", tables, manifest)
    guard(runtime, helper)
    digests = readback(runtime, output, tables)
    files = {}
    for table in tables:
        remote = output + "/" + table + ".csv"
        target = local_output / (table + ".csv")
        if target.exists() or target.is_symlink():
            raise FileExistsError(target)
        transfer("lab@primary:" + remote, str(target))
        if not target.is_file() or target.is_symlink():
            raise RuntimeError("nonregular transferred native CSV")
        with target.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
            os.fsync(stream.fileno())
        if digest != digests[remote]:
            raise RuntimeError("transferred native CSV bytes differ")
        files[table] = target
    if readback(runtime, output, tables) != digests:
        raise RuntimeError("native CSV output changed during transfer")
    guard(runtime, helper)
    root_command(runtime, f'test "$(zfs get -H -o value readonly {clone})" = on')
    history.save(
        local_output / "native-output.json", {"sha256": digests, "runtime": runtime}
    )
    return files, {
        "dataset": dataset,
        "snapshot": snapshot,
        "read_only_clone": clone,
        "native_recovery": recovered,
        "native_export": exported,
        "native_runtime": runtime,
        "export_sha256": digests,
        "scope": "Original retained dataset is never opened writable. Only a fresh clone is recovered/checkpointed, then exported read-only. Clone/snapshot retained through teardown; this is not an independent backup.",
    }
