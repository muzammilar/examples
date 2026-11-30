"""Controlled full shutdown: persistence and restart, with no HA claim."""

import shutil
import time
import uuid

import control as c


def rust_witness(containers):
    binding = c.rust_binding(c.rust_resources(containers))
    # Reconciliation and placement must remain identical. The physical report
    # itself includes fresh wait time and disk-space observations.
    del binding["files"]["physical-recovery.json"]
    return binding


def require_rust_witness(containers, expected):
    if rust_witness(containers) != expected:
        raise RuntimeError("Rust cold reopen fixture or its evidence changed")


def restart(retained):
    if retained is None:
        c.compose("up", "-d", "--wait", "--wait-timeout", "300", timeout=360)
        return
    current = c.inventory()
    require_rust_witness(current, retained)
    stopped = [v["Id"] for v in current.values() if not v["State"]["Running"]]
    if stopped:
        c.run(["docker", "start", *stopped], timeout=60)
    deadline = time.monotonic() + 300
    while True:
        current = c.inventory()
        if all(
            v["State"]["Running"]
            and v["State"].get("Health", {}).get("Status") == "healthy"
            for v in current.values()
        ):
            require_rust_witness(current, retained)
            return
        if time.monotonic() >= deadline:
            raise RuntimeError("Retained Rust containers did not become healthy")
        time.sleep(1)


def main():
    before = c.fixture_check()
    retained = None
    if c.s3_driver() == "rust":
        intent, _ = c.rust_receipt_paths()
        if intent.exists() or intent.is_symlink():
            raise RuntimeError("Rust cleanup already started; refusing cold reopen")
        retained = rust_witness(before)
    else:
        c.history()
        # No controller may overlap this full-stack operation.
        if c.compose("ps", "-q", "tools").split():
            raise RuntimeError("workload tools are still running")
    case = c.BASE / ("reopen-" + uuid.uuid4().hex)
    case.mkdir()
    c.save(case / "before.json", before)
    stop_attempted = False
    restart_verified = False
    started = time.monotonic()
    result = {
        "passed": False,
        "retained_containers": 0,
        "scope": "full shutdown; no workload or availability claim",
    }
    try:
        if retained is not None:
            c.save(case / "retained-witness.json", retained)
            for name in (
                "physical-baseline",
                "physical-recovery",
                "native-ring",
                "reconciliation",
            ):
                shutil.copy2(
                    c.BASE / (name + ".json"), case / ("prior-" + name + ".json")
                )
            c.verify(c.BASE)
            require_rust_witness(c.inventory(), retained)
        stop_attempted = True
        if retained is None:
            c.compose("stop", "--timeout", "30", *sorted(c.SERVICES), timeout=180)
        else:
            ids = retained["resources"]["containers"]
            c.run(["docker", "stop", "--time", "30", *ids], timeout=180)
        offline = c.inventory()
        if retained is not None:
            require_rust_witness(offline, retained)
        if any(v["State"]["Running"] for v in offline.values()):
            raise RuntimeError("full shutdown did not stop every owned process")
        c.save(case / "offline.json", offline)
        restart(retained)
        after = c.fixture_check()
        for name in c.SERVICES:
            if (
                after[name]["Id"] != before[name]["Id"]
                or after[name]["State"]["StartedAt"]
                == before[name]["State"]["StartedAt"]
            ):
                raise RuntimeError(
                    "expected retained container with a restarted process: " + name
                )
        restart_verified = True
        result["retained_containers"] = len(after)
        c.save(case / "after.json", after)
        c.verify(c.BASE)
        if retained is not None:
            require_rust_witness(c.inventory(), retained)
        for name in [
            "fixture",
            "reconciliation",
            "physical-recovery",
            "native-ring",
            "native-health",
            "native-statistics",
            "native-workers",
        ]:
            shutil.copy2(c.BASE / (name + ".json"), case / (name + ".json"))
        result["passed"] = True
    except BaseException as error:
        result["error"] = f"{type(error).__name__}: {error}"
        if stop_attempted and not restart_verified:
            try:
                restart(retained)
            except BaseException as fallback:
                result["restart_error"] = f"{type(fallback).__name__}: {fallback}"
                error.add_note(result["restart_error"])
        try:
            result["seconds"] = time.monotonic() - started
            c.save(case / "result.json", result)
        except Exception as evidence_error:
            error.add_note(f"Unable to save cold reopen failure: {evidence_error}")
        raise
    else:
        result["seconds"] = time.monotonic() - started
        c.save(case / "result.json", result)
    print((case / "result.json").read_text(), end="")


if __name__ == "__main__":
    main()
