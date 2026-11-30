"""Read-only native slot/part audit; SDK ownership and polling stay in Python."""

import json
import os
from pathlib import Path
import sys
import time

import workload as w
from native_health import run_audit


def native(mode, root, **request):
    if w.BUCKET != "lab-objects":
        raise RuntimeError("Physical audit requires the exact lab-objects bucket")
    return run_audit([mode, str(root.absolute())], request, timeout=1300)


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
