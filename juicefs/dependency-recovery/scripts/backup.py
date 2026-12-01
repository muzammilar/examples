"""Fenced logical-file evidence copy; this does not claim native backup/restore qualification."""

import hashlib
import json
import subprocess
import lab

SOURCES = lab.ROOT / "scripts/report-curator"
REPORTER = lab.ROOT / ".build/report-curator/release/juicefs-qualification-report"
INPUTS = (
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "src/audit.rs",
    "src/logical_copy.rs",
    "src/main.rs",
    "src/readiness.rs",
    "src/resources.rs",
    "src/teardown.rs",
)


def digest(path):
    if path.resolve() != path or not path.is_file():
        raise RuntimeError(f"Missing or linked logical copy input: {path}")
    value = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            value.update(block)
    return value.hexdigest()


def identity():
    sources = "".join(digest(SOURCES / name) for name in INPUTS)
    return hashlib.sha256(sources.encode("ascii")).hexdigest(), digest(REPORTER)


def preflight():
    pin = identity()
    declared = subprocess.check_output(
        [REPORTER, "--source-sha256"], env={}, text=True, timeout=15
    ).strip()
    if declared != pin[0] or identity() != pin:
        raise RuntimeError("Stale logical copy verifier; run make build-report")
    return pin


def native(mode, *paths, request, pin):
    if identity() != pin:
        raise RuntimeError("Logical copy verifier changed during backup")
    report = subprocess.run(
        [REPORTER, mode, lab.ROOT / "results", *paths],
        input=json.dumps(request, allow_nan=False),
        env={},
        capture_output=True,
        text=True,
        timeout=180,
    )
    if report.returncode:
        raise ValueError(report.stderr.strip() or "Logical copy verification failed")
    if identity() != pin:
        raise RuntimeError("Logical copy verifier changed during backup")
    return json.loads(report.stdout)


def preserve(path, fixture):
    pin = preflight()
    for role in ("files-writer", "files-reader", "cold-reader"):
        identifiers = lab.output(
            "docker",
            "ps",
            "--all",
            "--no-trunc",
            "--filter",
            "label=com.docker.compose.project=" + lab.PROJECT,
            "--filter",
            "label=com.docker.compose.service=" + role,
            "--quiet",
        ).split()
        if not identifiers:
            continue
        if len(identifiers) != 1:
            raise ValueError("Ambiguous workload owner")
        row = lab.owned(identifiers[0], role)
        if not row["State"]["Running"]:
            continue
        result = subprocess.run(
            ["docker", "exec", identifiers[0], "pgrep", "-x", "files-workload"],
            cwd=lab.ROOT,
            capture_output=True,
            text=True,
            timeout=15,
        )
        if result.returncode != 1 or result.stderr.strip():
            raise ValueError(
                "Cannot prove workload fencing before logical copy: " + role
            )
    metadata, _ = lab.dump(path)
    selection = {"runs": fixture["runs"], "uuid": fixture["uuid"]}
    plan = native("--logical-copy-plan", metadata, request=selection, pin=pin)
    archive = path / "logical-files.tar"
    lab.compose(
        "exec",
        "-T",
        "files-reader",
        "tar",
        "-C",
        "/mnt/lab",
        "-cf",
        "/results/" + str(archive.relative_to(lab.ROOT / "results")),
        "--",
        *plan["directories"],
        *plan["locks"],
        timeout=180,
    )
    report = native(
        "--logical-copy-verify",
        archive,
        metadata,
        request={**selection, "metadata_sha256": plan["metadata_sha256"]},
        pin=pin,
    )
    lab.save(path / "logical-copy-files.json", report["files"])
    receipt = report["receipt"]
    lab.save(path / "logical-copy.json", receipt)
    return receipt
