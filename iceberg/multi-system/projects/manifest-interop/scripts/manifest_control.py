"""Read-only, witnessed S3 manifest connection-close regression; never repairs data."""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess
import time
from urllib.parse import urlsplit
import uuid

import recovery_cleanup as cleanup
import recovery_control as control
from recovery_resources import ResourceSampler


def source_fixture(path, verification=None, inspection=None, *, assessor=None):
    path = Path(path)
    if ".." in path.parts:
        raise RuntimeError("case path contains traversal")
    case = cleanup.regular(
        path if path.is_absolute() else control.ROOT / path, cleanup.results_root()
    ).resolve()
    registered = {
        p.resolve(): metadata
        for group in cleanup.cases_by_volume().values()
        for p, metadata in group
    }
    if case not in registered:
        raise RuntimeError("manifest probe requires an exact registered recovery case")

    identity = require_assessor() if assessor is None else assessor
    selected = subprocess.run(
        [str(ASSESSOR), "--source-fixture"],
        input=json.dumps(
            {"case": str(case), "verification": verification, "inspection": inspection},
            allow_nan=False,
        ),
        capture_output=True,
        text=True,
        timeout=30,
        env={},
    )
    if assessor_identity() != identity:
        raise RuntimeError("Manifest assessor changed during source qualification")
    if selected.returncode:
        raise RuntimeError(
            selected.stderr.strip() or "Manifest source qualification failed"
        )

    fixture = json.loads(selected.stdout)
    metadata = registered[case]
    if json.dumps(fixture["metadata"], sort_keys=True) != json.dumps(
        metadata, sort_keys=True
    ):
        raise RuntimeError(
            "registered case metadata changed during source qualification"
        )
    artifacts = fixture["artifacts"]
    if fixture["verification"] is not None:
        validated = {}
        cleanup.check_verification(
            case, fixture["verification"], metadata, validated, 0
        )
        if any(
            artifacts[name] != validated[name]
            for name in artifacts.keys() & validated.keys()
        ):
            raise RuntimeError("source verification changed during selection")
        artifacts = artifacts | validated
    for name, checksum in fixture["artifacts"].items():
        if cleanup.digest(cleanup.regular(case / name, case)) != checksum:
            raise RuntimeError("source fixture changed during qualification: " + name)
    return (
        case,
        metadata,
        fixture["config"],
        fixture["snapshot"],
        fixture["known_rows"],
        artifacts,
    )


def active_fixture(metadata):
    storage, query = control.service("storage"), control.service("clickhouse")
    if any(
        not v["State"]["Running"]
        or v["State"]["OOMKilled"]
        or v["State"].get("Health", {}).get("Status") != "healthy"
        for v in (storage, query)
    ):
        raise RuntimeError("healthy owned storage/query required")
    name = control.data_volume(storage)
    (volume,) = json.loads(control.call(["docker", "volume", "inspect", name]))
    if (
        cleanup.volume_key(volume) != cleanup.volume_key(metadata["volume"])
        or volume.get("Labels", {}).get("com.docker.compose.project") != control.PROJECT
    ):
        raise RuntimeError("active native storage volume differs from source fixture")
    return storage, query


def survivors(storage, query):
    result = {}
    for role, original, service in (
        ("storage", storage, "storage"),
        ("query", query, "clickhouse"),
    ):
        current = control.owned(original["Id"], service)
        if (
            control.live_identity(current) != control.live_identity(original)
            or current["Image"] != original["Image"]
            or not current["State"]["Running"]
            or current["State"]["OOMKilled"]
        ):
            raise RuntimeError("unrelated storage/query survivor changed")
        result[role] = control.state(current)
    return result


PROJECT = Path(__file__).resolve().parents[1]
ASSESSOR = PROJECT / ".build/probe-replay/manifest-probe-replay"
ASSESSOR_INPUTS = (
    "CMakeLists.txt",
    "main.cpp",
    "replay.cpp",
    "replay.hpp",
    "evidence.cpp",
    "evidence.hpp",
    "fixture.cpp",
)


def assessor_sources():
    source = PROJECT / "probe-replay"
    return {
        name: cleanup.digest(cleanup.regular(source / name, PROJECT))
        for name in ASSESSOR_INPUTS
    }


def assessor_identity():
    if ASSESSOR.resolve() != ASSESSOR or not ASSESSOR.is_file():
        raise RuntimeError("Run make build-probe-replay before the manifest probe")
    sources = assessor_sources()
    return {
        "binary_sha256": cleanup.digest(ASSESSOR),
        "source_sha256": hashlib.sha256(
            "".join(sources.values()).encode("ascii")
        ).hexdigest(),
    }


def require_assessor():
    identity = assessor_identity()
    result = subprocess.run(
        [str(ASSESSOR), "--source-sha256"],
        capture_output=True,
        text=True,
        timeout=30,
        env={},
    )
    if (
        result.returncode
        or result.stdout.strip() != identity["source_sha256"]
        or assessor_identity() != identity
    ):
        raise RuntimeError(
            "Manifest assessor is stale or changed; rebuild it: " + result.stderr
        )
    return identity


def outcome(
    mode,
    state,
    report,
    requests,
    stderr,
    rows,
    metadata_prefix,
    *,
    assessor=None,
    evidence=None,
):
    identity = require_assessor() if assessor is None else assessor
    if assessor_identity() != identity:
        raise RuntimeError("Manifest assessor changed during the probe")
    observation = dict(
        mode=mode,
        state=state,
        report=report,
        requests=requests,
        stderr=stderr,
        rows=rows,
        metadata_prefix=metadata_prefix,
    )
    body = json.dumps(observation) + "\n"
    receipt = {
        **identity,
        "input_sha256": hashlib.sha256(body.encode("utf-8")).hexdigest(),
    }
    if evidence is not None:
        evidence.mkdir()
        control.save_text(evidence / "input.json", body)
        control.save(evidence / "started.json", receipt)
    try:
        result = subprocess.run(
            [str(ASSESSOR), "--assess"],
            input=body,
            text=True,
            capture_output=True,
            timeout=30,
            env={},
        )
    except subprocess.TimeoutExpired as error:
        if evidence is not None:
            try:
                for name, value in (("stdout", error.stdout), ("stderr", error.stderr)):
                    if isinstance(value, bytes):
                        value = value.decode("utf-8", errors="replace")
                    control.save_text(evidence / name, value or "")
                control.save(
                    evidence / "failure.json", {"error": repr(error), **receipt}
                )
            except BaseException as recording:
                error.add_note(
                    "Could not preserve assessor timeout evidence: " + repr(recording)
                )
        raise
    if evidence is not None:
        control.save_text(evidence / "stdout", result.stdout)
        control.save_text(evidence / "stderr", result.stderr)
        control.save(
            evidence / "completed.json", {"returncode": result.returncode, **receipt}
        )
    if result.returncode:
        raise RuntimeError("Manifest assessment failed: " + result.stderr)
    if assessor_identity() != identity:
        raise RuntimeError("Manifest assessor changed during assessment")
    decision = json.loads(result.stdout)
    if not isinstance(decision, dict) or any(
        type(decision.get(key)) is not bool
        for key in ("passed", "native_query_passed", "backend_contract_passed")
    ):
        raise RuntimeError("Manifest assessor emitted an invalid decision")
    return decision


def run_probe(
    case, mode, config, snapshot, rows, clients, sampler, plan, storage, query, assessor
):
    workload = case / ("recovery-" + case.name)
    previous = set(workload.glob("manifest-probe-*"))
    role = "manifest-" + mode
    client = control.start_client(
        case,
        role,
        "recovery-tools",
        "recovery-manifest-probe",
        {
            "RECOVERY_MANIFEST_MODE": mode,
            "RECOVERY_PROBE_METADATA": snapshot["metadata_location"],
            "RECOVERY_PROBE_SNAPSHOT": snapshot["snapshot_id"],
            "RECOVERY_PROBE_TABLE_UUID": snapshot["table_uuid"],
        },
        clients,
        sampler,
        plan,
    )
    control.wait_coverage(sampler, ["storage", "clickhouse", role], time.time_ns())
    control.release(client)
    deadline = time.monotonic() + config["verification_timeout_seconds"] + 30
    while True:
        value = control.inspect_client(client)
        if not value["State"]["Running"]:
            break
        if time.monotonic() > deadline:
            raise TimeoutError("native manifest probe did not end")
        time.sleep(0.25)
    value, _, stderr = control.observe_client(client)
    ended = control.retain_end(client, value)
    sampler.unbind(role)
    if (
        client.forced
        or client.aborted
        or value["State"]["StartedAt"] != client.initial["State"]["StartedAt"]
        or value["RestartCount"] != client.initial["RestartCount"]
    ):
        raise RuntimeError("probe process was replaced or externally stopped")
    fresh = set(workload.glob("manifest-probe-*")) - previous
    if len(fresh) != 1:
        raise RuntimeError("exactly one native probe directory required")
    directory = cleanup.regular(fresh.pop(), case)
    started = cleanup.load(directory / "started.json", case)
    native = cleanup.load(directory / "native-version.json", case)
    report = (
        cleanup.load(directory / "result.json", case)
        if (directory / "result.json").exists()
        else None
    )
    for record in (started, *([report] if report else [])):
        observed = record["snapshot"]
        if (
            record["run_id"] != case.name
            or record["config_sha256"] != cleanup.digest(workload / "config.json")
            or record["mode"] != mode
            or not isinstance(observed, dict)
            or type(observed.get("snapshot_id")) is not int
            or observed != snapshot
        ):
            raise RuntimeError("native probe report identity differs")
    if native != {"native_engine_version": "v" + control.DUCKDB_VERSION} or (
        report and report["native_engine_version"] != native["native_engine_version"]
    ):
        raise RuntimeError("actual native engine differs from selected lane")
    requests_path = cleanup.regular(directory / "requests.jsonl", case)
    if not requests_path.read_bytes().endswith(b"\n"):
        raise RuntimeError("native request witness is empty/torn")
    prefix = (
        "/warehouse"
        + urlsplit(snapshot["metadata_location"]).path.rsplit("/", 1)[0]
        + "/"
    )
    result = outcome(
        mode,
        value["State"],
        report,
        control.history(requests_path),
        stderr,
        rows,
        prefix,
        assessor=assessor,
        evidence=directory / "assessment",
    )
    return {
        "mode": mode,
        "engine": native["native_engine_version"],
        "native_exit": ended,
        "probe": str(directory.relative_to(case)),
        "survivors": survivors(storage, query),
        **result,
    }


def run(path, verification=None, inspection=None):
    assessor = require_assessor()
    control.local_docker()
    source, metadata, config, snapshot, rows, artifacts = source_fixture(
        path, verification, inspection, assessor=assessor
    )
    storage, query = active_fixture(metadata)  # Before launching any helper.
    case = cleanup.regular(
        cleanup.results_root() / "manifest-io" / str(uuid.uuid4()) / source.name,
        cleanup.results_root(),
    )
    plan = control.profile(case, storage, query)
    workload = case / ("recovery-" + case.name)
    workload.mkdir(parents=True)
    config_name = f"recovery-{source.name}/config.json"
    source_config = cleanup.regular(source / config_name, source)
    control.save_text(
        workload / "config.json", source_config.read_bytes().decode("utf-8")
    )
    if cleanup.digest(workload / "config.json") != artifacts[config_name]:
        raise RuntimeError("copied configuration bytes differ")
    frozen = control.sources()
    control.save(
        case / "invocation.json",
        {
            "source_case": str(source.relative_to(control.ROOT)),
            "source_artifacts": artifacts,
            "source_sha256": frozen,
            "assessor": assessor,
            "snapshot": snapshot,
            "known_rows": rows,
            "engine": control.DUCKDB_VERSION,
            "scope": "Read-only count/checksum and manifest-fault diagnostic; not capacity or complete production qualification.",
        },
    )
    control.save(
        case / "profile.json", plan | {"network_ids": sorted(plan["network_ids"])}
    )
    sampler = ResourceSampler(case, env=control.DOCKER_ENV)
    sampler.bind("storage", storage["Id"], "/data")
    sampler.bind("clickhouse", query["Id"], "/var/lib/clickhouse")
    clients, results, failure, errors = {}, [], None, []
    try:
        sampler.start()
        for mode in ("healthy", "drop-data-manifest"):
            results.append(
                run_probe(
                    case,
                    mode,
                    config,
                    snapshot,
                    rows,
                    clients,
                    sampler,
                    plan,
                    storage,
                    query,
                    assessor,
                )
            )
    except BaseException as error:
        failure = error
    finally:
        for client in clients.values():
            if not (client.directory / "ended.json").exists():
                try:
                    value = control.abort_client(client)
                    control.observe_client(client)
                    control.retain_end(client, value, reason="probe failure cleanup")
                except BaseException as error:
                    errors.append({"client": client.role, "error": repr(error)})
                    failure = failure or error
        try:
            _, resources = sampler.close()
            control.save(case / "resource-summary.json", resources)
        except BaseException as error:
            errors.append({"resources": repr(error)})
            failure = failure or error
    try:
        if (
            assessor_identity() != assessor
            or control.sources() != frozen
            or any(
                cleanup.digest(cleanup.regular(source / p, source)) != checksum
                for p, checksum in artifacts.items()
            )
        ):
            raise RuntimeError("source/controller evidence changed during probe")
    except BaseException as error:
        errors.append({"source_freshness": repr(error)})
        failure = failure or error
    passed = failure is None and len(results) == 2 and all(r["passed"] for r in results)
    control.save(
        case / "result.json",
        {
            "passed": passed,
            "results": results,
            "error": repr(failure) if failure else None,
            "cleanup_errors": errors,
            "reproduced_native_abort": any(
                r.get("reproduced_native_abort") for r in results
            ),
            "completed_ns": time.time_ns(),
        },
    )
    print(case.relative_to(control.ROOT), flush=True)
    if not passed:
        raise failure or RuntimeError(
            "native abort fails the backend error-handling contract"
        )
    return case


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", required=True)
    selector = parser.add_mutually_exclusive_group()
    selector.add_argument("--verification-id")
    selector.add_argument("--inspection-id")
    args = parser.parse_args()
    signal.signal(signal.SIGTERM, control.interrupt_controller)
    results = cleanup.results_root()
    results.mkdir(exist_ok=True)
    descriptor = os.open(
        results / "controller.lock", os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o644
    )
    with os.fdopen(descriptor, "a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        run(args.case, args.verification_id, args.inspection_id)


if __name__ == "__main__":
    main()
