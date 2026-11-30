"""Controlled full shutdown: persistence and restart, with no HA claim."""

import shutil
import time
import uuid

import control as c


def ensure_idle():
    # Compose ps omits run --rm containers, including our writer and reader.
    ids = c.run(
        [
            "docker",
            "ps",
            "-q",
            "--filter",
            "label=com.docker.compose.project=" + c.PROJECT,
            "--filter",
            "label=com.docker.compose.oneoff=True",
        ]
    ).split()
    if ids:
        raise RuntimeError("owned one-off workload/check containers are still running")


def main():
    audit_image = c.require_physical_audit()
    ensure_idle()
    before = c.fixture_check(audit_image)
    c.history()
    case = c.BASE / ("reopen-" + uuid.uuid4().hex)
    case.mkdir()
    c.save(case / "before.json", before)
    shutil.copy2(
        c.BASE / "physical-baseline.json", case / "pre-reopen-physical-baseline.json"
    )
    stopped = False
    success = False
    started = time.monotonic()
    try:
        stopped = True
        c.compose("stop", "--timeout", "30", *sorted(c.SERVICES), timeout=180)
        offline = c.inventory()
        if any(v["State"]["Running"] for v in offline.values()):
            raise RuntimeError("full shutdown did not stop every owned process")
        c.save(case / "offline.json", offline)
        c.compose("up", "-d", "--wait", "--wait-timeout", "300", timeout=360)
        after = c.fixture_check(audit_image)
        for name in c.SERVICES:
            if (
                after[name]["Id"] != before[name]["Id"]
                or after[name]["State"]["StartedAt"]
                == before[name]["State"]["StartedAt"]
            ):
                raise RuntimeError(
                    "expected retained container with a restarted process: " + name
                )
        c.verify(c.BASE, audit_image, keep_golden=True)
        c.save(case / "after.json", after)
        for name in [
            "fixture",
            "reconciliation",
            "physical-recovery",
            "physical-baseline",
            "native-health",
            "native-membership",
            "native-formats",
        ]:
            shutil.copy2(c.BASE / (name + ".json"), case / (name + ".json"))
        success = True
    finally:
        if stopped and not success:
            c.compose("up", "-d", "--wait", "--wait-timeout", "300", timeout=360)
        c.save(
            case / "result.json",
            {
                "passed": success,
                "seconds": time.monotonic() - started,
                "retained_containers": len(c.SERVICES),
                "scope": "full shutdown; no workload or availability claim",
            },
        )
    print((case / "result.json").read_text(), end="")


if __name__ == "__main__":
    main()
