"""Read each hash-bound object directly from the three owned volume servers."""

import hashlib
import json
from pathlib import Path
import sys
from urllib.parse import quote
from urllib.request import HTTPRedirectHandler, ProxyHandler, build_opener


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, request, response, code, message, headers, new_url):
        return None


OPENER = build_opener(ProxyHandler({}), NoRedirect())
OWNERS = {f"volume{i}:8080" for i in range(1, 4)}
EVIDENCE_LIMIT = 16 * 1024 * 1024


def get(url, limit=EVIDENCE_LIMIT):
    with OPENER.open(url, timeout=15) as response:
        body = response.read(limit + 1)
    if len(body) > limit:
        raise ValueError("Native response exceeds the expected bound")
    return body


def copies(key, sha256, expected_size):
    meta = json.loads(
        get(
            "http://filer1:8888/buckets/juicefs/"
            + quote(key, safe="/")
            + "?metadata=true"
        )
    )
    chunks = sorted(meta.get("chunks") or [], key=lambda c: int(c.get("offset", 0)))
    if not chunks:
        raise ValueError("Expected direct object chunks")
    digests = [hashlib.sha256() for _ in range(3)]
    offset = 0
    for chunk in chunks:
        if (
            chunk.get("is_chunk_manifest")
            or chunk.get("cipher_key")
            or int(chunk.get("offset", 0)) != offset
        ):
            raise ValueError("Unsupported native object layout")
        length = int(chunk["size"])
        if not 0 < length <= expected_size - offset:
            raise ValueError("Unsupported native chunk length")
        fid = chunk["file_id"]
        owners = json.loads(
            get(
                "http://master1:9333/dir/lookup?volumeId="
                + quote(fid.split(",")[0], safe="")
            )
        )["locations"]
        if len(owners) != 3 or {o["url"] for o in owners} != OWNERS:
            raise ValueError("Not three native volume owners")
        for i in range(3):
            value = get(
                f"http://volume{i+1}:8080/{quote(fid,safe=',')}?proxied=true", length
            )
            if len(value) != length:
                raise ValueError("Native length mismatch")
            digests[i].update(value)
        offset += length
    if offset != expected_size or any(d.hexdigest() != sha256 for d in digests):
        raise ValueError("Native replica body mismatch")
    return len(chunks) * 3, offset * 3


def verify_inputs(root, inputs):
    for name, expected in inputs.items():
        path = root / name
        if (
            not path.is_relative_to(root)
            or path.resolve(strict=True) != path
            or not path.is_file()
        ):
            raise ValueError(f"Unexpected evidence path: {name}")
        with path.open("rb") as stream:
            observed = hashlib.sha256(stream.read(EVIDENCE_LIMIT + 1)).hexdigest()
        if observed != expected:
            raise ValueError(f"Native audit evidence changed: {name}")


def verify(plan, root):
    inputs = plan["inputs"]
    if "fixture.json" not in inputs or len(inputs) < 2:
        raise ValueError("Missing audit fixture or metadata binding")
    verify_inputs(root, inputs)
    counts = dict(
        acks=0,
        ambiguous=0,
        logical_bytes=0,
        native_replica_reads=0,
        native_replica_bytes=0,
    )
    ambiguous_states = []
    for body in plan["required"]:
        reads, size = copies(body["key"], body["sha256"], body["bytes"])
        counts["native_replica_reads"] += reads
        counts["native_replica_bytes"] += size
        counts["acks"] += 1
        counts["logical_bytes"] += body["bytes"]
    for entry in plan["ambiguous"]:
        state = entry["state"].copy()
        if body := entry["body"]:
            reads, size = copies(body["key"], body["sha256"], body["bytes"])
            state.update(
                complete_body=True,
                native_replica_reads=reads,
                native_replica_bytes=size,
            )
        ambiguous_states.append(state)
    counts["ambiguous"] = len(ambiguous_states)
    verify_inputs(root, inputs)
    note = (
        "Every ACK slice has identical logical and native stored bytes; metadata/WAL/replicas are separate amplification"
        if counts["acks"]
        else "The fixture has no publications. No native bodies were read."
    )
    return dict(
        passed=True,
        **counts,
        ambiguous_states=ambiguous_states,
        compression="none",
        measured_data_ratio=1.0,
        note=note,
    )


if __name__ == "__main__":
    try:
        print(json.dumps(verify(json.load(sys.stdin), Path("/results"))))
    finally:
        print(
            json.dumps(
                dict(
                    tool_counters={
                        name: (Path("/sys/fs/cgroup") / name).read_text()
                        for name in (
                            "cpu.stat",
                            "memory.current",
                            "memory.peak",
                            "memory.events",
                            "io.stat",
                        )
                    }
                )
            ),
            flush=True,
        )
