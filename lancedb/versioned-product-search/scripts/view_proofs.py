"""Source-bound native verification of preserved shared-catalog SDK exports."""

import hashlib
import json
from pathlib import Path
import subprocess


ROOT = Path(__file__).absolute().parents[1]
SOURCES = ("CMakeLists.txt", "main.cpp")
BINARY = ROOT / ".build/catalog-view-audit/lancedb-view-audit"
LIMIT = 4 * 1024 * 1024
_PIN = None


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in (path, *path.parents)):
        raise ValueError("missing or linked catalog verifier input: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    material = "".join(
        name + ":" + digest(ROOT / "catalog-view-audit" / name) + "\n"
        for name in SOURCES
    )
    return hashlib.sha256(material.encode()).hexdigest(), digest(BINARY)


def audit_views(report, root, members, documents):
    global _PIN
    before = identity()
    if _PIN is not None and before != _PIN:
        raise ValueError("catalog verifier changed during this controller run")
    compiled = subprocess.check_output(
        [BINARY, "source-sha256"], env={}, text=True, timeout=10
    ).strip()
    if compiled != before[0] or identity() != before:
        raise ValueError("stale catalog verifier; run make build-view-audit")
    _PIN = before
    request = json.dumps(
        {"report": report, "members": members, "documents": documents}, allow_nan=False
    )
    if len(request.encode()) > LIMIT:
        raise ValueError("catalog audit request exceeds 4 MiB")
    result = subprocess.run(
        [BINARY, "audit", Path(root).absolute()],
        input=request,
        capture_output=True,
        text=True,
        timeout=900,
        env={},
    )
    if identity() != before:
        raise ValueError("catalog verifier changed during validation")
    if result.returncode or result.stderr:
        raise ValueError(result.stderr.strip() or "catalog proof rejected")
    if len(result.stdout.encode()) > LIMIT:
        raise ValueError("catalog audit response exceeds 4 MiB")

    def unique(pairs):
        value = dict(pairs)
        if len(value) != len(pairs):
            raise ValueError("duplicate catalog proof fields")
        return value

    proof = json.loads(result.stdout, object_pairs_hook=unique)
    if (
        not isinstance(proof, dict)
        or proof.get("scope") != "views-of-one-shared-catalog"
        or proof.get("all_required_views_identical") is not True
        or not isinstance(proof.get("views"), dict)
        or set(proof["views"]) != set(members)
    ):
        raise ValueError("invalid native catalog proof contract")
    hashes = set()
    for view in proof["views"].values():
        if (
            not isinstance(view, dict)
            or type(view.get("rows")) is not int
            or view["rows"] != documents
            or type(view.get("visible_latest_nonack_versions")) is not int
            or not 0 <= view["visible_latest_nonack_versions"] <= documents
            or not isinstance(view.get("logical_sha256"), str)
            or len(view["logical_sha256"]) != 64
            or set(view["logical_sha256"]) - set("0123456789abcdef")
        ):
            raise ValueError("invalid native catalog view receipt")
        hashes.add(view["logical_sha256"])
    if len(hashes) != 1:
        raise ValueError("native catalog proof claims unequal views")
    return proof
