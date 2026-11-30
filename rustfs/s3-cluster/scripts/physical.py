"""Read-only native slot/part audit; SDK ownership and polling stay in Python."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time

import workload as w

HERE = Path(__file__).resolve().parent
PROJECT = HERE.parent
BINARY = HERE / "rustfs-physical-audit"
if not BINARY.exists():
    BINARY = PROJECT / ".build/physical-audit/debug/rustfs-physical-audit"
SOURCE_INPUTS = ("Cargo.toml", "Cargo.lock", "build.rs", "src/lib.rs", "src/main.rs")


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in [path, *path.parents]):
        raise RuntimeError("Missing or linked physical audit tooling: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def source_sha():
    packaged = HERE / "physical-audit-source.sha256"
    if packaged.exists():
        digest(packaged)
        value = packaged.read_text().strip()
        if len(value) != 64 or any(c not in "0123456789abcdef" for c in value):
            raise RuntimeError("Invalid packaged physical audit source identity")
        return value
    return hashlib.sha256(
        "".join(
            digest(PROJECT / "physical-audit" / name) for name in SOURCE_INPUTS
        ).encode()
    ).hexdigest()


def native(mode, root, **request):
    if w.BUCKET != "lab-objects":
        raise RuntimeError("Physical audit requires the exact lab-objects bucket")
    before = source_sha(), digest(BINARY)
    compiled = subprocess.check_output(
        [str(BINARY), "--source-sha256"], text=True, timeout=15, env={}
    ).strip()
    if compiled != before[0]:
        raise RuntimeError(
            "Physical auditor is stale; run make build-physical-audit or rebuild tools"
        )
    completed = subprocess.run(
        [str(BINARY), mode, str(root.absolute())],
        input=json.dumps(request),
        text=True,
        capture_output=True,
        timeout=1300,
        env={},
    )
    if completed.returncode:
        raise RuntimeError(completed.stderr.strip() or "Native physical audit failed")
    if (source_sha(), digest(BINARY)) != before:
        raise RuntimeError("Physical auditor changed during validation")
    return json.loads(completed.stdout)


def formats(root=Path("/disks")):
    return native("formats", root)


def files(key, node, root=Path("/disks")):
    return native("files", root, key=key, node=node)


def fingerprints(keys, root=Path("/disks")):
    return native("fingerprints", root, keys=sorted(keys))


def missing_metadata(keys, root=Path("/disks")):
    return native("missing-metadata", root, keys=sorted(keys))


def main():
    mode = sys.argv[1]
    if mode not in ["snapshot", "wait"]:
        raise ValueError("unknown physical mode")
    _, required = w.Store.__new__(w.Store).expected(
        fault=(w.ROOT / "churn.jsonl").exists()
    )
    membership = w.load("native-membership")
    request = {"keys": sorted(required), "membership": membership}
    if mode == "snapshot":
        print(json.dumps(native("snapshot", Path("/disks"), **request)), flush=True)
        return
    request["baseline"] = w.load("physical-baseline")
    started = time.monotonic()
    while True:
        checked = native("evaluate", Path("/disks"), **request)
        identity = checked["native-formats"]
        missing, changed = checked["missing_metadata"], checked["changed_payload_keys"]
        if not missing and not changed:
            value = {
                "objects": len(required),
                "physical_metadata_copies": 4 * len(required),
                "retained_immutable_payload_files": checked[
                    "retained_immutable_payload_files"
                ],
                "missing_metadata_copies": 0,
                "changed_payload_fingerprints": 0,
                "native_deployment": identity["deployment"],
                "wait_seconds": time.monotonic() - started,
                "docker_data_free_bytes": min(
                    os.statvfs(f"/disks/{i}").f_bavail
                    * os.statvfs(f"/disks/{i}").f_frsize
                    for i in range(4)
                ),
                "scope": "four metadata paths; every retained out-of-line immutable part file; inline decoding remains native",
            }
            print(
                json.dumps({"native-formats": identity, "physical-recovery": value}),
                flush=True,
            )
            return
        if time.monotonic() - started > 1200:
            print(
                json.dumps(
                    {
                        "native-formats": identity,
                        "physical-failure": {
                            "missing_metadata": missing,
                            "changed_payload_keys": changed,
                        },
                    }
                ),
                flush=True,
            )
            raise RuntimeError(
                "native physical census/fingerprint recovery deadline exceeded"
            )
        print(
            "Physical recovery pending:",
            len(missing),
            "metadata;",
            len(changed),
            "payload keys",
            flush=True,
            file=sys.stderr,
        )
        time.sleep(2)


if __name__ == "__main__":
    main()
