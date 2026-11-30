"""Read three native zone copies against the host's bound journal proof."""

import hashlib
import json
import os
from pathlib import Path
import sys
from urllib.error import HTTPError
from urllib.parse import quote
from urllib.request import urlopen


def get(url):
    with urlopen(url, timeout=15) as response:
        return response.read()


def verify_inputs(root, proof):
    hashes = proof["inputs_sha256"]
    http = root / "native-http/fixture.json"
    if (
        http.parent.is_symlink()
        or http.is_symlink()
        or http.exists() != ("native-http/fixture.json" in hashes)
    ):
        raise RuntimeError("HTTP fixture changed after journal proof")

    def open_input(name):
        path = root / name
        if (
            not path.is_relative_to(root)
            or path.resolve() != path
            or not path.is_file()
        ):
            raise RuntimeError("Missing or linked journal proof input: " + name)
        return path.open("rb")

    fixture_names = ["fixture.json"]
    if http.exists():
        fixture_names.append("native-http/fixture.json")
    expected = set(fixture_names)
    roster = []
    for name in fixture_names:
        with open_input(name) as stream:
            data = stream.read()
        if hashlib.sha256(data).hexdigest() != hashes.get(name):
            raise RuntimeError("Journal proof input changed: " + name)
        prefix = name.removesuffix("fixture.json")
        roster.extend((prefix, run) for run in json.loads(data)["runs"])
    if roster != [(c["prefix"], c["run"]) for c in proof["corpora"]]:
        raise RuntimeError("Journal proof run roster differs from fixture")
    expected.update(prefix + "journals/" + run + ".jsonl" for prefix, run in roster)
    if set(hashes) != expected:
        raise RuntimeError("Journal proof input roster differs from fixture")
    for name in sorted(expected - set(fixture_names)):
        with open_input(name) as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != hashes[name]:
                raise RuntimeError("Journal proof input changed: " + name)


def main(proof=None, root=Path("/results")):
    if proof is None:
        proof = json.load(sys.stdin)
    verify_inputs(root, proof)
    locations = {}
    for node in range(3):
        status = json.loads(get(f"http://volume{node}:8080/status?pretty=y"))
        for volume in status.get("Volumes") or []:
            locations.setdefault(str(volume["Id"]), []).append(node)
    counts = {
        "files": 0,
        "logical_bytes": 0,
        "direct_replica_reads": 0,
        "physical_body_bytes": 0,
        "acks": 0,
        "ambiguous_present": 0,
        "ambiguous_absent": 0,
    }
    for corpus in proof["corpora"]:
        run, prefix = corpus["run"], corpus["prefix"]
        counts["acks"] += corpus["acks"]
        for row in corpus["attempts"]:
            seq, acknowledged = row["sequence"], row["outcome"] == "ack"
            observation = (
                root
                / "observed-publications"
                / (prefix.replace("/", "-") + run + "-" + str(seq) + ".json")
            )
            try:
                metadata = json.loads(
                    get(f"http://filer0:8888/{prefix}{run}/{seq}?metadata=true")
                )
            except HTTPError as error:
                if error.code != 404 or acknowledged or observation.exists():
                    raise
                try:
                    metadata = json.loads(
                        get(f"http://filer1:8888/{prefix}{run}/{seq}?metadata=true")
                    )
                except HTTPError as second:
                    if second.code != 404:
                        raise
                    counts["ambiguous_absent"] += 1
                    continue
            if int(metadata["FileSize"]) != row["bytes"]:
                raise RuntimeError("Filer size differs from witness")
            chunks = sorted(
                metadata.get("chunks") or [], key=lambda v: int(v.get("offset", 0))
            )
            if not chunks:
                raise RuntimeError(
                    "This bounded large-file corpus requires direct chunks"
                )
            digests = [hashlib.sha256() for _ in range(3)]
            offset = 0
            for chunk in chunks:
                if (
                    chunk.get("is_chunk_manifest")
                    or chunk.get("cipher_key")
                    or int(chunk.get("offset", 0)) != offset
                ):
                    raise RuntimeError("Unexpected chunk layout")
                fid = chunk["file_id"]
                if set(locations[fid.split(",")[0]]) != {0, 1, 2}:
                    raise RuntimeError("Not three zone owners")
                for node in range(3):
                    body = get(
                        f'http://volume{node}:8080/{quote(fid,safe=",")}?proxied=true'
                    )
                    if len(body) != int(chunk["size"]):
                        raise RuntimeError("Direct replica size mismatch")
                    digests[node].update(body)
                    counts["direct_replica_reads"] += 1
                    counts["physical_body_bytes"] += len(body)
                offset += int(chunk["size"])
            if offset != row["bytes"] or any(
                d.hexdigest() != row["sha256"] for d in digests
            ):
                raise RuntimeError("Native replica body mismatch")
            counts["files"] += 1
            counts["logical_bytes"] += row["bytes"]
            if not acknowledged:
                counts["ambiguous_present"] += 1
                expected = {k: row[k] for k in ("run", "sequence", "bytes", "sha256")}
                if observation.exists():
                    if json.loads(observation.read_text()) != expected:
                        raise RuntimeError("Observed publication differs from original")
                else:
                    observation.parent.mkdir(exist_ok=True)
                    with observation.open("x") as stream:
                        stream.write(json.dumps(expected) + "\n")
                        stream.flush()
                        os.fsync(stream.fileno())
    verify_inputs(root, proof)
    print(json.dumps(counts))


if __name__ == "__main__":
    main()
