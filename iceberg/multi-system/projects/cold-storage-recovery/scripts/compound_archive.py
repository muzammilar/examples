"""Preserve the identified reader-abort/storage-OOM failure without passing it.

Publication requires the caller's controller lock and local-Docker preflight.
Offline replay is independent of the retired Docker objects. This terminal
protocol authorizes guarded fixture teardown, never operational qualification.
"""

import hashlib
import json
from pathlib import Path
import subprocess
import time
import uuid

import cold_cleanup
import cold_readback as readback
import recovery_cleanup as cleanup
import recovery_control as control

RUN_ID = "2b463a19-1a8c-43bf-b84d-5a0fa03f5836"
CASE_SHA = "607c3d6b3048cd5268c3d3b9ba743575d11d7927262eef354c36adc46d9167c1"
SOURCE_SHA = "f2ab00f0e237364e73ae95db19df5ce435f8d83e9622a5844ac03c80e07343d8"
ORIGINAL_SHA = "938d76ae6c542a349e7d1b2baf184b23fe448620c1c516ffd4079d6f2d7fd22d"
CHECKPOINT_ID = "c5f56820-970c-4eb3-82b1-a783ab526c06"
ARCHIVE_SHA = "db3d7b51ca0fd33f4d05b80d35f472df3a0f35d94470d27d526bc07234a0cb0c"
BASELINE_ID = "0a1b3af7-e6c1-4aba-84db-cef69b0eb4e9"
BASELINE_SHA = "2f570be462a7457974157141a5bec6a50d87e112b2ddd9a0c5b5640eeda48c32"
READBACK_ID = "0aaeb59c-fca3-4687-8337-12c38b57313d"
PROOF_SHA = "8fef08326984c226d76f4134ddcadf36bfa828a743775ab92cd1fce1c93a348a"
TABLE_UUID = "f4bf9a2a-70e7-4668-ac30-112a8acd9b94"
BODY_SHA = "404308f8e350e15a3ca87416cd1f712b66f2506aed41b9d38eb1c41ba432b1c0"
DIRECTORY = "compound-archives"
STATUS = "failed-but-preserved"
EXPECTED_TABLES = {
    RUN_ID: TABLE_UUID,
    "f1b2af24-f6c2-4bd2-8e44-a35392666f23": "1fc2ed32-ff57-4799-93c8-e8f64ae113a1",
}


def _hash(value):
    return hashlib.sha256(
        json.dumps(value, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()


def _case(value):
    case = cold_cleanup.owned(value)
    if case.name != RUN_ID:
        raise RuntimeError("only the identified compound failure may be preserved")
    return case


PROJECT = Path(__file__).resolve().parents[1]
BINARY = PROJECT / ".build/original-evidence/compound-original-evidence"
NATIVE_INPUTS = (
    "CMakeLists.txt",
    "main.cpp",
    "evidence.cpp",
    "evidence.hpp",
    "files.hpp",
    "prefault.cpp",
    "prefault.hpp",
    "preservation.cpp",
    "planned_preservation.cpp",
    "verification.cpp",
    "retirement.cpp",
    "cold_cleanup.cpp",
    "registry.cpp",
    "lifecycle.cpp",
    "readback.cpp",
)


def _checker_identity():
    inputs = [PROJECT / "original-evidence" / name for name in NATIVE_INPUTS]
    for path in [BINARY, *inputs]:
        if not path.is_file() or any(p.is_symlink() for p in [path, *path.parents]):
            raise RuntimeError(
                "Run make build-original-evidence; checker inputs must be regular"
            )
    return (
        hashlib.sha256("".join(cleanup.digest(p) for p in inputs).encode()).hexdigest(),
        cleanup.digest(BINARY),
    )


def original_evidence(value):
    """Read-only native proof of the original operational failure and its seals."""
    case = _case(value)
    return run_evidence_checker([str(case), control.PROJECT])


def run_evidence_checker(arguments, *, request=None):
    before = _checker_identity()
    receipt = subprocess.check_output(
        [str(BINARY), "--source-sha256"], text=True, timeout=30, env={}
    ).strip()
    if receipt != before[0] or _checker_identity() != before:
        raise RuntimeError("Native evidence checker is stale; rebuild it")
    completed = subprocess.run(
        [str(BINARY), *arguments],
        input=None if request is None else json.dumps(request, allow_nan=False),
        text=True,
        capture_output=True,
        timeout=120,
        env={},
    )
    if completed.returncode == 3 and arguments[0] in {
        "--check-fixture-registry",
        "--check-lifecycle",
    }:
        raise FileNotFoundError(completed.stderr.strip())
    if completed.returncode:
        raise RuntimeError(completed.stderr.strip() or "Native evidence check failed")
    if _checker_identity() != before:
        raise RuntimeError("Native evidence checker changed during validation")
    return json.loads(completed.stdout)


def fingerprint(case):
    """Actual failed evidence, including partial maintenance; no invented final proof."""
    case = _case(case)
    evidence = original_evidence(case)
    return {
        "files": {
            str((case / n).relative_to(control.ROOT)): sha
            for n, sha in evidence["artifacts"].items()
        },
        "latest_operation_ns": evidence["latest_operation_ns"],
    }


def _preservation(case, metadata):
    parent = cleanup.results_root() / "cold-storage" / CHECKPOINT_ID
    parent, checkpoint, restored = readback.checkpoint(parent)
    if (
        cleanup.volume_key(checkpoint["source_volume"])
        != cleanup.volume_key(metadata["volume"])
        or cleanup.digest(parent / "storage.tar.gz") != ARCHIVE_SHA
    ):
        raise RuntimeError("cold archive is not the pinned original native fixture")
    _, _, baseline_path, baseline, witnesses = readback.fixture(
        case, BASELINE_ID, checkpoint["source_volume"]
    )
    if cleanup.digest(baseline_path) != BASELINE_SHA:
        raise RuntimeError("source diagnostic body proof changed")
    root = parent / "native-readback" / READBACK_ID
    selected = cold_cleanup.plan(root, "readback")
    return run_evidence_checker(
        ["--check-preservation-proof", str(case)],
        request={
            "checkout": str(control.ROOT),
            "checkpoint": str(parent),
            "readback": str(root),
            "baseline": baseline,
            "witnesses": witnesses,
            "selected_artifacts": selected["artifacts"],
            "restored": restored,
            "pins": {
                "run_id": RUN_ID,
                "archive_sha256": ARCHIVE_SHA,
                "baseline_id": BASELINE_ID,
                "baseline_sha256": BASELINE_SHA,
                "proof_sha256": PROOF_SHA,
                "table_uuid": TABLE_UUID,
                "body_sha256": BODY_SHA,
            },
        },
    )


def _native_fences(clients):
    identifiers = set(
        control.call(["docker", "ps", "--all", "--no-trunc", "-q"]).split()
    )
    running = control.call(
        [
            "docker",
            "ps",
            "--no-trunc",
            "-q",
            "--filter",
            "label=org.examples.recovery.run=" + RUN_ID,
        ]
    ).split()
    if running:
        raise RuntimeError("live actor still references the failed run")
    fences = []
    for client in clients:
        record, launch = client["record"], client["launch"]
        native = None
        if record["id"] in identifiers:
            raw = control.owned(record["id"], launch["service"])
            labels = raw["Config"]["Labels"]
            native = control.state(raw)
            if (
                native != record
                or raw["Name"] != "/" + launch["name"]
                or labels.get("org.examples.recovery.run") != RUN_ID
                or labels.get("org.examples.recovery.invocation")
                != launch["invocation"]
            ):
                raise RuntimeError("fresh native process fencing/identity differs")
        fences.append(
            {"directory": client["directory"], "record": record, "native": native}
        )
    return {
        "all_container_ids": sorted(identifiers),
        "running_run_ids": running,
        "fences": fences,
        "observed_ns": time.time_ns(),
    }


def _archive_identity(evidence, preservation):
    return {
        "case_sha256": CASE_SHA,
        "source_seal_sha256": SOURCE_SHA,
        "original_seal_sha256": ORIGINAL_SHA,
        "artifacts": evidence["artifacts"],
        "artifacts_fingerprint": _hash(evidence["artifacts"]),
        "failure_fingerprint": evidence["failure_fingerprint"],
        "preservation_fingerprint": _hash(preservation),
    }


def preserved_case(value, stamp, require_fresh=True):
    """Offline check_case hook; a preservation pass never changes operational failure."""
    case = _case(value)
    attempts = []
    for directory in (case / DIRECTORY).glob("*"):
        cleanup.valid_uuid(directory.name)
        invocation = cleanup.load(directory / "invocation.json", case)
        if invocation["run_id"] != RUN_ID or invocation["archive_id"] != directory.name:
            raise RuntimeError("compound archive invocation identity differs")
        attempts.append((invocation["started_ns"], directory, invocation))
    if not attempts:
        raise RuntimeError("compound failure requires a completed preservation archive")
    _, directory, invocation = max(attempts)
    cleanup.regular(directory / "receipt.json", case).stat()
    evidence = original_evidence(case)
    preservation = _preservation(case, evidence["metadata"])
    receipt_artifacts = run_evidence_checker(
        ["--check-compound-receipt", str(case)],
        request={
            "invocation": invocation,
            "identity": _archive_identity(evidence, preservation),
            "preservation": preservation,
            "native_tables": EXPECTED_TABLES,
            "volume": evidence["metadata"]["volume"],
            "clients": evidence["clients"],
            "fixture": stamp,
            "require_fresh": require_fresh,
        },
    )
    artifacts = evidence["artifacts"] | {
        "@external:" + n: sha for n, sha in preservation["external_artifacts"].items()
    } | receipt_artifacts
    return {
        "case": str(case.relative_to(control.ROOT)),
        "run_id": RUN_ID,
        "verification_id": preservation["verification_id"],
        "verification_sha256": PROOF_SHA,
        "table_uuid": TABLE_UUID,
        "artifacts": artifacts,
        "original_status": "failed",
        "data_preservation_passed": True,
    }


def archive_case(value):
    """Caller holds controller.lock/local_docker; this function never mutates the SUT."""
    case = _case(value)
    evidence = original_evidence(case)
    preservation = _preservation(case, evidence["metadata"])
    directory = cleanup.regular(case / DIRECTORY / str(uuid.uuid4()), case)
    directory.mkdir(parents=True)
    invocation = {
        "run_id": RUN_ID,
        "archive_id": directory.name,
        "started_ns": time.time_ns(),
    }
    control.save(directory / "invocation.json", invocation)
    try:
        inventory, groups = cleanup.project_inventory(), cleanup.cases_by_volume()
        key = cleanup.volume_key(evidence["metadata"]["volume"])
        if cleanup.current_volume(inventory) != key:
            raise RuntimeError(
                "current original native fixture differs from checkpoint"
            )
        native_heads = cleanup.catalog_recoveries(
            control.service("storage"), snapshots=True
        )
        native = {run: head["table_uuid"] for run, head in native_heads.items()}
        if (
            set(native) != {c.name for c, _ in groups[key]}
            or native != EXPECTED_TABLES
            or native_heads[RUN_ID] != preservation["snapshot"]
        ):
            raise RuntimeError(
                "current native UUID inventory differs from preserved fixture"
            )
        stamp = cleanup.fixture_stamp(groups[key])
        native_fences = _native_fences(evidence["clients"])
        if (
            original_evidence(case) != evidence
            or _preservation(case, evidence["metadata"]) != preservation
        ):
            raise RuntimeError("preserved evidence changed during native fencing")
        if (
            cleanup.catalog_recoveries(control.service("storage"), snapshots=True)
            != native_heads
        ):
            raise RuntimeError(
                "native catalog head changed during preservation publication"
            )
        receipt = {
            "passed": False,
            "status": STATUS,
            "original_status": "failed",
            "data_preservation_passed": True,
            "run_id": RUN_ID,
            "archive_id": directory.name,
            **_archive_identity(evidence, preservation),
            "invocation": invocation,
            "volume": evidence["metadata"]["volume"],
            "preservation": preservation,
            "fixture": stamp,
            "native_fences": native_fences,
            "native_tables": native,
            "native_heads": native_heads,
            "completed_ns": time.time_ns(),
            "scope": "Terminal preservation before guarded teardown only. Original reader abort, storage OOM and uncompleted compactor recovery remain FAILED. Archive and restored volumes are retained; no production, availability or performance qualification.",
        }
    except BaseException as primary:
        try:
            control.save(
                directory / "receipt.json",
                {
                    "passed": False,
                    "status": "failed-preservation",
                    "data_preservation_passed": False,
                    "invocation": invocation,
                    "error": repr(primary),
                    "completed_ns": time.time_ns(),
                },
            )
        except BaseException as secondary:
            primary.add_note(
                "Could not preserve failed publication: " + repr(secondary)
            )
        raise
    control.save(directory / "receipt.json", receipt)
    preserved_case(case, stamp)
    return directory / "receipt.json"
