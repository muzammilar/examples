"""Archive one sealed pre-fault baseline failure without passing its unrun test.

The two original seals and the completed audit's aggregate hash are explicit
allowlists, not a policy for arbitrary failed runs. Original native lifecycle
facts are fixed by those bytes; every owner is inspected again at publication.
"""

import hashlib
import json
import subprocess
from pathlib import Path
import time
import uuid

import recovery_cleanup as cleanup
import recovery_control as control

RUN_ID = "f1b2af24-f6c2-4bd2-8e44-a35392666f23"
AUDIT_ID = "2e43e19d-c3f6-4964-875c-97c29907beaa"
SOURCE_FILE = "preservation/source-bb372de4951a450a87199e3e0eedeba5/manifest.json"
SOURCE_SHA = "f1b621ec72ddf1d9162070af1f9d27935a74850bf691f264446e572080a1ede5"
ORIGINAL_FILE = "preservation/original-artifacts-bb372de4951a450a87199e3e0eedeba5.json"
ORIGINAL_SHA = "9d23c9a27aa160391e685eb19de8ceea24e3deeb32aa0472cf396e8926335165"
# SHA256 of canonical {case-relative file: SHA256} over 28 audit/export/tool
# files. The independently qualified audit includes stable all-append catalogs,
# complete bodies, Parquet counters and the finalized normal verifier lifecycle.
AUDIT_SHA = "3a0c169543da109cea9109f7af3d877223574d36f67e4fbe8012db5daaf95d5f"
STATUS = "failed-but-archived"


def _native(case, mode, **options):
    # One local build identity, with separate compound/prefault proof models.
    from compound_archive import BINARY, _checker_identity

    before = _checker_identity()
    compiled = subprocess.check_output(
        [str(BINARY), "--source-sha256"], text=True, timeout=30, env={}
    ).strip()
    if compiled != before[0] or _checker_identity() != before:
        raise RuntimeError("Prefault proof checker is stale; rebuild original-evidence")
    pins = dict(
        run_id=RUN_ID,
        audit_id=AUDIT_ID,
        source_file=SOURCE_FILE,
        source_sha=SOURCE_SHA,
        original_file=ORIGINAL_FILE,
        original_sha=ORIGINAL_SHA,
        audit_sha=AUDIT_SHA,
    )
    completed = subprocess.run(
        [str(BINARY), "--prefault-" + mode, str(case)],
        input=json.dumps({"pins": pins, **options}),
        text=True,
        capture_output=True,
        timeout=120,
        env={},
    )
    if completed.returncode:
        raise RuntimeError(completed.stderr.strip() or "Prefault proof check failed")
    if _checker_identity() != before:
        raise RuntimeError("Prefault proof checker changed during validation")
    return json.loads(completed.stdout)


def _native_fences(case, fences):
    for fence in fences:
        recorded = {
            key: fence[key] for key in ("id", "image_id", "state", "restart_count")
        }
        value = control.owned(fence["id"], fence["service"])
        labels = value["Config"]["Labels"]
        if (
            control.state(value) != recorded
            or labels.get("org.examples.recovery.run") != case.name
            or labels.get("org.examples.recovery.invocation")
            != Path(fence["directory"]).name
        ):
            raise RuntimeError("native pre-fault client fence differs")


def clients(case, original_dirs, manifest, *, cutoff=None, native=False):
    checked = _native(case, "clients", originals=sorted(original_dirs), cutoff=cutoff)
    if native:
        _native_fences(case, checked["fences"])
    manifest.update(checked["artifacts"])
    return checked["fences"]


def audit_artifacts(case):
    checked = _native(case, "audit")
    return checked["checksum"], checked["artifacts"], case / checked["directory"]


def evidence(case, *, cutoff=None, native=False):
    case = cleanup.regular(Path(case).resolve(), cleanup.results_root())
    checked = _native(case, "evidence", cutoff=cutoff)
    metadata, reference, manifest = (
        checked["metadata"],
        checked["reference"],
        checked["artifacts"],
    )
    # The independent full-body/export/native-version verifier stays unchanged.
    proof = cleanup.check_verification(
        case, reference, metadata, manifest, checked["audit_started_ns"]
    )
    if native:
        _native_fences(case, checked["fences"])
    return metadata, reference, proof, checked["fences"], manifest


def receipt_fields(case, metadata, reference, proof, fences, invocation):
    return {
        "passed": False,
        "status": STATUS,
        "data_preservation_passed": True,
        "fault_injected": False,
        "run_id": case.name,
        "retirement_id": invocation["retirement_id"],
        "invocation": invocation,
        **reference,
        "case_sha256": cleanup.digest(case / "case.json"),
        "source_seal_sha256": SOURCE_SHA,
        "original_seal_sha256": ORIGINAL_SHA,
        "audit_artifacts_sha256": AUDIT_SHA,
        "snapshot": proof["snapshot"],
        "data_verified_ns": proof["utc_ns"],
        "native_fences": fences,
        "volume": metadata["volume"],
    }


def archived_base(case):
    attempts = []
    for directory in (case / "retirements").glob("*"):
        invocation = cleanup.load(directory / "invocation.json", case)
        if invocation["run_id"] != case.name or invocation[
            "retirement_id"
        ] != cleanup.valid_uuid(directory.name):
            raise RuntimeError("pre-fault archive invocation identity differs")
        attempts.append((invocation["started_ns"], directory, invocation))
    if not attempts:
        raise RuntimeError(
            "known failed baseline needs a completed preservation archive"
        )
    _, directory, invocation = max(attempts)
    receipt = cleanup.load(directory / "receipt.json", case)
    if receipt.get("data_preservation_passed") is not True:
        raise RuntimeError("pre-fault archive failed or incomplete")
    metadata, reference, proof, fences, manifest = evidence(
        case, cutoff=receipt["completed_ns"]
    )
    expected = receipt_fields(case, metadata, reference, proof, fences, invocation)
    if any(receipt.get(key) != value for key, value in expected.items()):
        raise RuntimeError("pre-fault archive identity/seal/fence differs")
    cleanup.add_artifact(manifest, directory / "invocation.json", case)
    if manifest != receipt["artifacts"]:
        raise RuntimeError("pre-fault archive artifact manifest changed")
    cleanup.add_artifact(manifest, directory / "receipt.json", case)
    # Later read-only history attempts belong to their new receipts, not the old
    # archive's frozen manifest. Their fencing is still mandatory.
    sealed = cleanup.load(case / ORIGINAL_FILE, case)
    original_dirs = {
        str(Path(name).parent)
        for name in sealed["files"]
        if name.endswith("/launch.json")
    }
    clients(case, original_dirs, manifest)
    return receipt, directory / "receipt.json", manifest


def archive_case(case, audit_directory):
    """Caller holds controller.lock and pins local_docker; no SUT mutation occurs."""
    case = Path(case).resolve()
    if Path(audit_directory).resolve() != case / "preservation" / (
        "data-verification-" + AUDIT_ID
    ):
        raise RuntimeError("only the known completed data audit may be adopted")
    metadata, reference, proof, _, _ = evidence(case)
    directory = case / "retirements" / str(uuid.uuid4())
    directory.mkdir(parents=True)
    invocation = {
        "run_id": case.name,
        "retirement_id": directory.name,
        "started_ns": time.time_ns(),
    }
    control.save(directory / "invocation.json", invocation)
    try:
        inventory, groups = cleanup.project_inventory(), cleanup.cases_by_volume()
        key = cleanup.volume_key(metadata["volume"])
        if cleanup.current_volume(inventory) != key:
            raise RuntimeError("pre-fault archive current volume differs")
        tables = cleanup.catalog_recoveries(control.service("storage"))
        if (
            set(tables) != {item.name for item, _ in groups[key]}
            or tables[case.name] != proof["snapshot"]["table_uuid"]
        ):
            raise RuntimeError("pre-fault archive native UUID set differs")
        stamp = cleanup.fixture_stamp([(case, metadata)])
        if proof["utc_ns"] < stamp["latest_operation_ns"]:
            raise RuntimeError("data audit predates an operation on this case")
        metadata, reference, proof, fences, manifest = evidence(case, native=True)
        cleanup.add_artifact(manifest, directory / "invocation.json", case)
        receipt = {
            **receipt_fields(case, metadata, reference, proof, fences, invocation),
            "verification_scope": "Historical audit only; later volume faults require normal verify-history before teardown",
            "fixture": stamp,
            "artifacts": manifest,
            "completed_ns": time.time_ns(),
        }
    except BaseException as primary:
        try:
            control.save(
                directory / "receipt.json",
                {
                    "passed": False,
                    "status": "failed-prefault-archive",
                    "data_preservation_passed": False,
                    "run_id": case.name,
                    "retirement_id": directory.name,
                    "invocation": invocation,
                    "error": repr(primary),
                    "completed_ns": time.time_ns(),
                },
            )
        except BaseException as secondary:
            primary.add_note("Could not save failed archive: " + repr(secondary))
        raise
    control.save(directory / "receipt.json", receipt)
    archived_base(case)
    return directory / "receipt.json"
