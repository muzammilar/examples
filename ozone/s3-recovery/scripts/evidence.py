"""Ozone evidence: example-owned local lab."""

import json
import hashlib
import time
from compose_lab import RESULTS, admin, compose, save, workload


def records(directory):
    rows = []
    for name in ("writer.jsonl", "multipart.jsonl"):
        path = directory / name
        if path.exists():
            for line in path.read_text().splitlines(keepends=True):
                if line.endswith("\n"):
                    rows.append(json.loads(line))
    return rows


def reconcile_unacknowledged(directory):
    rows = records(directory)
    if any(row["outcome"] == "ack" for row in rows):
        raise RuntimeError("Cannot treat acknowledged data as a precondition attempt")
    visible = json.loads(
        admin(
            "sh",
            "key",
            "list",
            "--prefix",
            f"cases/{directory.name}/",
            "/s3v/ozone-lab",
        )
    )
    expected = {
        row["item"]["key"]: row["item"] for row in rows if row["outcome"] == "invoked"
    }
    observed = []
    for key in visible:
        name = key["name"]
        if name not in expected:
            raise RuntimeError("Unexpected published object in original failed case")
        read = compose(
            "run",
            "--rm",
            "--no-deps",
            "--env",
            "AWS_ACCESS_KEY_ID=hadoop",
            "--env",
            "AWS_SECRET_ACCESS_KEY=local-ozone-secret-only",
            "--env",
            "AWS_DEFAULT_REGION=local",
            "--env",
            "AWS_MAX_ATTEMPTS=1",
            "--env",
            "AWS_EC2_METADATA_DISABLED=true",
            "--env",
            "AWS_CONFIG_FILE=/dev/null",
            "--env",
            "AWS_SHARED_CREDENTIALS_FILE=/dev/null",
            "admin",
            "sh",
            "-ec",
            'aws --endpoint-url http://object-store:8333 --cli-connect-timeout 5 --cli-read-timeout 10 s3api get-object --bucket ozone-lab --key "$1" /tmp/diagnostic-body --query ContentLength --output text; sha256sum /tmp/diagnostic-body',
            "sh",
            name,
            capture=True,
        ).stdout.splitlines()
        size, sha = int(read[0]), read[1].split()[0]
        if size != expected[name]["bytes"] or sha != expected[name]["sha256"]:
            raise RuntimeError("Published ambiguous object differs from source witness")
        observed.append({"key": name, "bytes": size, "sha256": sha})
    proof = {
        "original_case_passed": False,
        "scope": "Native namespace and independent private S3 read after failed unacknowledged attempt; not workload qualification",
        "acknowledged": 0,
        "published_ambiguous": observed,
        "at_ns": time.time_ns(),
    }
    save(directory / f"reconciled-no-ack-{time.time_ns()}.json", proof)
    return proof


def source_digest():
    digest = hashlib.sha256()
    cases = sorted((RESULTS / "cases").glob("*/writer.jsonl"))
    if not cases:
        raise RuntimeError("No source acknowledgement case to verify")
    for journal in cases:
        directory = journal.parent
        for name in (
            "fixture.json",
            "writer.jsonl",
            "multipart.jsonl",
            "case-status.json",
        ):
            path = directory / name
            if path.exists():
                digest.update(path.read_bytes())
    return digest.hexdigest()


def verify_all():
    proof = source_digest()
    passed_cases = 0
    for journal in sorted((RESULTS / "cases").glob("*/writer.jsonl")):
        directory = journal.parent
        status = json.loads((directory / "case-status.json").read_text())
        if not status["passed"]:
            reconcile_unacknowledged(directory)
            continue
        workload("verify", directory.name)
        passed_cases += 1

    if not passed_cases:
        raise RuntimeError(
            "No completed acknowledged-object case; precondition failures are not a pass"
        )
    if source_digest() != proof:
        raise RuntimeError("Source witnesses changed during verification")
    return proof
