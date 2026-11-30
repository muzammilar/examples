"""Controlled full shutdown: persistence and restart, with no HA claim."""

import shutil
import time
import uuid

import control as c


def main():
    before = c.fixture_check()
    c.history()
    case = c.BASE / ("reopen-" + uuid.uuid4().hex)
    case.mkdir()
    c.save(case / "before.json", before)
    # No controller may overlap this full-stack operation.
    ids = c.compose("ps", "-q", "tools").split()
    if ids:
        raise RuntimeError("workload tools are still running")
    stopped = False
    success = False
    started = time.monotonic()
    try:
        stopped = True
        c.compose("stop", "--timeout", "30", *sorted(before), timeout=180)
        offline = c.inventory()
        c.topology("offline", before=before, offline=offline)
        c.save(case / "offline.json", offline)
        c.compose("up", "-d", "--wait", "--wait-timeout", "300", timeout=360)
        after = c.fixture_check()
        c.topology("reopened", before=before, offline=offline, after=after)
        c.verify(c.BASE)
        c.save(case / "after.json", after)
        for name in [
            "fixture",
            "reconciliation",
            "physical-recovery",
            "replica-byte-audit",
            "metadata-audit",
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
                "retained_containers": len(before),
                "scope": "full shutdown; no workload or availability claim",
            },
        )
    print((case / "result.json").read_text(), end="")


if __name__ == "__main__":
    main()
