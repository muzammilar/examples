"""Read the planned, finalized blocks on one DataNode's local filesystem."""

import hashlib
import json
from pathlib import Path
import sys


def read_blocks(files, volume, pool):
    if not pool.startswith("BP-") or Path(pool).name != pool:
        raise ValueError("Invalid block pool path")
    finalized = volume / pool / "current/finalized"
    if not finalized.is_dir() or finalized.resolve() != finalized:
        raise ValueError("Missing or linked finalized block pool: " + pool)
    needed = {block["id"] for file in files.values() for block in file["blocks"]}
    paths = {}
    for path in finalized.rglob("blk_*"):
        if path.name not in needed:
            continue
        if not path.is_file() or path.is_symlink() or path.name in paths:
            raise ValueError("Invalid or duplicate finalized block: " + path.name)
        paths[path.name] = path
    if paths.keys() != needed:
        raise ValueError(
            "Missing finalized block: " + ", ".join(sorted(needed - paths.keys()))
        )

    results = {}
    for name, file in files.items():
        digest = hashlib.sha256()
        count = 0
        for block in file["blocks"]:
            with paths[block["id"]].open("rb") as stream:
                start = count
                for chunk in iter(lambda: stream.read(2**20), b""):
                    digest.update(chunk)
                    count += len(chunk)
                if count - start != block["bytes"]:
                    raise ValueError("Wrong finalized block size: " + block["id"])
        results[name] = {"sha256": digest.hexdigest(), "bytes": count}
    return results


if __name__ == "__main__":
    files, pool = json.loads(sys.argv[1]), sys.argv[2]
    print(json.dumps(read_blocks(files, Path("/data/data/current"), pool)))
