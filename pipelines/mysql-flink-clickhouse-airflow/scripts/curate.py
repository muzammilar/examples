"""Publish compact numeric evidence; retain failed attempts and raw-file provenance."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / ".build/report-evidence/cdc-report-evidence"
NATIVE_INPUTS = tuple(
    ROOT / "report-evidence" / name
    for name in ("CMakeLists.txt", "main.cpp", "correctness.cpp", "evidence.hpp")
)
KINDS = [
    "read-committed-control",
    "connector-lifecycle",
    "backfill-recovery",
    "worker-recovery",
]


def load(path):
    return json.loads(path.read_text())


def digest(path):
    if not path.is_file() or any(part.is_symlink() for part in (path, *path.parents)):
        raise RuntimeError("Expected a regular native report input: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def native_identity():
    sources = "".join(digest(path) for path in NATIVE_INPUTS)
    return hashlib.sha256(sources.encode("ascii")).hexdigest(), digest(BINARY)


def case_summary(path, status, identity):
    if native_identity() != identity:
        raise RuntimeError("Native report checker changed during publication")
    result = subprocess.run(
        [BINARY, ROOT],
        input=json.dumps(
            {"evidence": str(path.relative_to(ROOT)), "status": status}, allow_nan=False
        ),
        text=True,
        capture_output=True,
        timeout=120,
        env={},
    )
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Native case report failed")
    if native_identity() != identity:
        raise RuntimeError("Native report checker changed during publication")
    return json.loads(result.stdout)


def case_file(path):
    if not path.is_file() or path.resolve() != path:
        raise RuntimeError("Expected an owned regular case file: " + str(path))
    return path


def select_cases():
    root = ROOT / "results/cases"
    markers = sorted(
        (case_file(path) for path in root.glob("*/status.json")),
        key=lambda p: p.stat().st_mtime_ns,
    )
    if not markers:
        raise RuntimeError("No executed case statuses")
    fixture = load(markers[-1])["fixture"]
    latest = {}
    failed = []
    for marker in markers:
        value = load(marker)
        if value["fixture"] != fixture:
            continue
        if not value["passed"]:
            failed.append({"evidence": str(marker.parent.relative_to(ROOT)), **value})
        if value["kind"] in KINDS:
            latest[value["kind"]] = (marker, value)
    if set(latest) != set(KINDS) or any(
        value["passed"] is not True for _, value in latest.values()
    ):
        raise RuntimeError(
            "The latest required case set has not passed; preserve and diagnose it"
        )
    runs_with_status = {marker.parent for marker in markers}
    newest_completed = markers[-1].stat().st_mtime_ns
    began = {
        kind: case_file(marker.with_name("case.json")).stat().st_mtime_ns
        for kind, (marker, _) in latest.items()
    }
    for manifest in root.glob("*/case.json"):
        if manifest.parent in runs_with_status:
            continue
        case = load(case_file(manifest))
        if case["kind"] not in KINDS:
            continue
        threshold = (
            began[case["kind"]] if case["fixture"] == fixture else newest_completed
        )
        if manifest.stat().st_mtime_ns >= threshold:
            raise RuntimeError("Required case has no terminal status: " + str(manifest))
    return fixture, latest, failed


def publish(destination, report):
    if destination.parent.resolve() != destination.parent or destination.is_symlink():
        raise RuntimeError("Refuse linked qualification report destination")
    destination.parent.mkdir(exist_ok=True)
    with tempfile.NamedTemporaryFile(
        mode="w",
        encoding="utf-8",
        dir=destination.parent,
        prefix=".qualification-",
        delete=False,
    ) as stream:
        temporary = Path(stream.name)
        try:
            json.dump(report, stream, indent=2, allow_nan=False)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
            stream.close()
            os.replace(temporary, destination)
        finally:
            temporary.unlink(missing_ok=True)


def main():
    identity = native_identity()
    compiled = subprocess.check_output(
        [BINARY, "--source-sha256"], text=True, timeout=15, env={}
    ).strip()
    if compiled != identity[0] or native_identity() != identity:
        raise RuntimeError(
            "Native report checker is stale; run make build-report-evidence"
        )
    selected = select_cases()
    fixture, latest, failed = selected
    cases = {
        kind: case_summary(marker.parent, status, identity)
        for kind, (marker, status) in latest.items()
    }

    streams = []
    for path in sorted((ROOT / "results").glob("resources-*.jsonl")):
        with case_file(path).open() as source:
            header = json.loads(next(source))
        commands = header.get("command", [])
        if header.get("fixture") == fixture and any(
            name in commands
            for name in [
                "production-cases",
                "connector-case",
                "backfill-case",
                "worker-case",
            ]
        ):
            streams.append((path, header))
    coverage = {}
    for kind, (marker, _) in latest.items():
        begin = (marker.parent / "case.json").stat().st_mtime_ns
        finish = marker.stat().st_mtime_ns
        candidates = [
            (p, h)
            for p, h in streams
            if h["run_id"] <= begin and p.stat().st_mtime_ns + 5_000_000_000 >= finish
        ]
        if not candidates:
            raise RuntimeError("No resource stream covers executed case: " + kind)
        chosen, header = max(candidates, key=lambda item: item[1]["run_id"])
        coverage.setdefault(chosen, (header, []))[1].append(kind)
    resources = []
    for stream, (header, kinds) in coverage.items():
        summary = json.loads(
            subprocess.check_output(
                [sys.executable, str(ROOT / "scripts/resource_report.py"), str(stream)],
                text=True,
            )
        )
        if summary["environment"] != header:
            raise RuntimeError("Resource stream environment changed: " + str(stream))
        resources.append(
            {
                "cases_covered": kinds,
                "scope": "Entire observed Make invocation; may include other failed attempts in that invocation. These are not isolated per-case cost comparisons.",
                "summary": summary,
            }
        )
    completed = ROOT / "results" / ("down-" + fixture + ".json")
    report = {
        "classification": "Level 3 focused CDC correctness/recovery and resource diagnostics; no capacity ranking",
        "fixture": fixture,
        "contract": load(ROOT / "config/contract.json"),
        "cases": cases,
        "failed_attempts": failed,
        "resources": resources,
        "infrastructure_cleanup": [
            load(p)
            for p in sorted((ROOT / "results").glob("docker-down-*/status.json"))
            if load(p).get("fixture") == fixture
        ],
        "teardown": (
            load(completed) if completed.exists() else {"state": "not yet executed"}
        ),
        "measurement_limits": [
            "Actors are rate-limited and faults are serial. Operation timings are not saturated backend throughput or a comparison with another pipeline.",
            "Recent-read ages are sampled first-observation upper bounds, not a latency distribution over every write.",
            "Disk phases are allocated-volume snapshots, not continuous transient peaks. Each shared checkpoint/log volume is counted once; all replicas are included.",
            "Container I/O counters do not establish physical device latency, queue depth or physical power-loss durability. Inspect current-incarnation native io.stat and sampled reset-aware deltas separately.",
            "Named-volume disk snapshots exclude image layers, container writable layers, Docker-engine log storage and raw host evidence. They are backend data allocation, not whole-host occupied space.",
            "Resource windows cover the selected test invocations, including their preflight/final verification. They are not a seed-inclusive end-to-end pipeline throughput measurement; startup/seed observations remain separate raw evidence.",
            "All roles share one physical Docker VM. Metadata, source primary, JobManager and checkpoint storage remain explicit single failure points.",
        ],
    }
    if native_identity() != identity or select_cases() != selected:
        raise RuntimeError("Qualification changed during publication")
    destination = ROOT / "reports/QUALIFICATION.json"
    publish(destination, report)
    print(destination.relative_to(ROOT))


if __name__ == "__main__":
    main()
