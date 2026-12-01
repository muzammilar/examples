"""Preserve explicitly reviewed failed runs without changing their verdicts.

Plans pin original seals and an independently restored full-body proof. Receipts
do not synthesize missing operational evidence or make a failed run pass.
"""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import time
import uuid

import cold_cleanup
import cold_readback
import cold_storage
from compound_archive import run_evidence_checker
import recovery_cleanup as cleanup
import recovery_control as control

PLANS = control.ROOT / "config/failed-preservation-plans.json"
DIRECTORY = "preservation-receipts"


def _native(operation, case, **fields):
    return run_evidence_checker(
        ["--check-planned-preservation", str(case)],
        request={
            "operation": operation,
            "checkout": str(control.ROOT),
            "plans": str(PLANS),
            **fields,
        },
    )


def read_plans():
    body = cleanup.regular(PLANS, control.ROOT).read_bytes()
    return json.loads(body), hashlib.sha256(body).hexdigest()


def plan_for(case):
    plans, _ = read_plans()
    return plans.get(case.name)


def local_path(root, name):
    path = Path(name)
    if path.is_absolute() or not path.parts or ".." in path.parts:
        raise RuntimeError("preservation reference escaped its owner")
    return cleanup.regular(root / path, root)


def controller_source(name):
    """Materialize only owned source or a repository-tracked shared source link."""
    relative = Path(name)
    if relative.is_absolute() or not relative.parts or ".." in relative.parts:
        raise RuntimeError("controller source escaped the example")
    path = control.ROOT / relative
    target = path.resolve()
    if target == path:
        return cleanup.regular(path, control.ROOT)
    repository = control.ROOT.parents[1]
    cleanup.regular(target, repository)
    control.call(
        [
            "git",
            "-C",
            str(repository),
            "ls-files",
            "--error-unmatch",
            "--",
            str(target.relative_to(repository)),
        ]
    )
    return target


def original_evidence(value, *, plan=None):
    case = cleanup.regular(Path(value).absolute(), cleanup.results_root())
    if plan is None:
        plan = plan_for(case)
    if not plan or local_path(control.ROOT, plan["case"]) != case:
        raise RuntimeError("failed run has no matching reviewed preservation plan")
    return run_evidence_checker(
        ["--failed-preservation", str(case)],
        request={
            "plan": plan,
            "project": control.PROJECT,
            "kinds": sorted(cleanup.CASE_KINDS),
        },
    )


def fingerprint(case):
    evidence = original_evidence(case)
    return {
        "files": {
            str((case / n).relative_to(control.ROOT)): sha
            for n, sha in evidence["files"].items()
        },
        "latest_operation_ns": evidence["latest_operation_ns"],
    }


def preservation(case, evidence):
    plan = evidence["plan"]
    parent = (
        cleanup.results_root()
        / "cold-storage"
        / cleanup.valid_uuid(plan["checkpoint"]["id"])
    )
    parent, checkpoint, restored = cold_readback.checkpoint(parent)
    if cleanup.digest(parent / "storage.tar.gz") != plan["checkpoint"][
        "archive_sha256"
    ] or cleanup.volume_key(checkpoint["source_volume"]) != cleanup.volume_key(
        evidence["metadata"]["volume"]
    ):
        raise RuntimeError("reviewed checkpoint is not the original failed fixture")
    _, _, baseline_path, baseline, witnesses = cold_readback.fixture(
        case, plan["baseline"]["verification_id"], checkpoint["source_volume"]
    )
    if (
        cleanup.digest(baseline_path) != plan["baseline"]["sha256"]
        or baseline["qualified"] is not False
        or baseline["diagnostic"] is not True
    ):
        raise RuntimeError("baseline must retain its reviewed failed qualification")
    root = parent / "native-readback" / cleanup.valid_uuid(plan["readback"]["id"])
    selected = cold_cleanup.plan(root, "readback")
    return _native(
        "projection",
        case,
        plan=plan,
        checkpoint=str(parent),
        readback=str(root),
        baseline=baseline,
        witnesses=witnesses,
        selected_artifacts=selected["artifacts"],
        restored=restored,
    )


def native_fences(case, clients):
    # A failed inspect is never evidence that a process disappeared.
    identifiers = set(
        control.call(["docker", "ps", "--all", "--no-trunc", "-q"]).split()
    )
    if control.call(
        [
            "docker",
            "ps",
            "-q",
            "--filter",
            "label=org.examples.recovery.run=" + case.name,
        ]
    ).strip():
        raise RuntimeError("failed-case actor is still running")
    fences = []
    for client in clients:
        record, launch = client["record"], client["launch"]
        value = None
        if record["id"] in identifiers:
            raw = control.owned(record["id"], launch["service"])
            labels = raw["Config"]["Labels"]
            value = control.state(raw)
            if (
                value != record
                or labels.get("org.examples.recovery.run") != case.name
                or labels.get("org.examples.recovery.invocation")
                != launch["invocation"]
            ):
                raise RuntimeError("native actor identity or terminal fence differs")
        fences.append(
            {"directory": client["directory"], "record": record, "native": value}
        )
    return {
        "all_container_ids": sorted(identifiers),
        "fences": fences,
        "observed_ns": time.time_ns(),
    }


def archive(case):
    """Read-only publication; no teardown hook consumes this receipt yet."""
    case = Path(case).absolute()
    plans, plan_sha256 = read_plans()
    evidence = original_evidence(case, plan=plans.get(case.name, {}))
    proof = preservation(case, evidence)
    sources = control.sources()
    if sources.get(str(PLANS.relative_to(control.ROOT))) != plan_sha256:
        raise RuntimeError("preservation plan changed before source capture")
    directory = cleanup.regular(case / DIRECTORY / str(uuid.uuid4()), case)
    directory.mkdir(parents=True)
    invocation = {
        "run_id": case.name,
        "archive_id": directory.name,
        "started_ns": time.time_ns(),
        "plan_sha256": plan_sha256,
        "source_sha256": sources,
    }
    control.save(directory / "invocation.json", invocation)
    try:
        for name, sha in invocation["source_sha256"].items():
            source = controller_source(name)
            data = source.read_bytes()
            if hashlib.sha256(data).hexdigest() != sha:
                raise RuntimeError("controller source changed before preservation")
            destination = local_path(directory, "controller-source/" + name)
            destination.parent.mkdir(parents=True, exist_ok=True)
            control.save_text(destination, data.decode())
        heads = cleanup.catalog_recoveries(control.service("storage"), snapshots=True)
        if heads.get(case.name) != proof["snapshot"]:
            raise RuntimeError("current native head differs from the restored snapshot")
        fences = native_fences(case, evidence["clients"])
        # Recheck the source and entire original witness after the external proof.
        if (
            cleanup.digest(PLANS) != plan_sha256
            or original_evidence(case, plan=evidence["plan"]) != evidence
            or control.sources() != invocation["source_sha256"]
        ):
            raise RuntimeError("evidence or controller changed during preservation")
        receipt = {
            "passed": False,
            "original_status": "failed",
            "data_preservation_passed": True,
            "run_id": case.name,
            "invocation": invocation,
            "artifacts": evidence["files"],
            "preservation": proof,
            "native_heads": heads,
            "native_fences": fences,
            "completed_ns": time.time_ns(),
            "teardown_authorized": False,
        }
    except BaseException as error:
        control.save(
            directory / "receipt.json",
            {
                "passed": False,
                "data_preservation_passed": False,
                "invocation": invocation,
                "error": repr(error),
                "completed_ns": time.time_ns(),
            },
        )
        raise
    control.save(directory / "receipt.json", receipt)
    return directory / "receipt.json"


def read_receipt(path, case):
    return _native("read", case, file=str(path), checkout=str(case))


def replay(case):
    """Recheck the latest receipt offline; any newer incomplete attempt blocks it."""
    case = cleanup.regular(Path(case).absolute(), cleanup.results_root())
    selected = _native("select", case)
    evidence = original_evidence(case, plan=selected["plan"])
    proof = preservation(case, evidence)
    result = _native(
        "replay",
        case,
        selected=selected,
        files=evidence["files"],
        clients=evidence["clients"],
        preservation=proof,
    )
    return Path(result)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("case")
    parser.add_argument("--replay", action="store_true")
    args = parser.parse_args()
    with cold_storage.controller_lock() as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if args.replay:
            path = replay(args.case)
        else:
            control.local_docker()
            path = archive(args.case)
        print(path.relative_to(control.ROOT))
