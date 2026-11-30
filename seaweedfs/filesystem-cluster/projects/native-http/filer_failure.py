"""Live HTTP writer/reader through proven simultaneous filer process loss."""

from contextlib import ExitStack
import json
import time
import uuid

import http_project as http
import production


def main():
    production.reporter_identity()
    stop_root = http.ROOT / "results/native-http"
    directory = stop_root / ("filer-failure-" + str(time.time_ns()))
    directory.mkdir()
    http.lab.save(directory / "status.json", {"passed": False})
    http.lab.audit(directory)
    path = stop_root / "fixture.json"
    fixture = json.loads(path.read_text())
    if fixture["stage"] != "ready":
        raise RuntimeError("HTTP correctness gate has not passed")
    run = uuid.uuid4().hex
    before = {
        role: production.inspect(role) for role in [*http.lab.STORAGE, "http-workload"]
    }
    http.lab.save(directory / "before.json", before)
    production.fault_admission("baseline", before=before)
    fixture["runs"].append(run)
    http.lab.save(path, fixture)
    seed = fixture["runs"][0]
    with ExitStack() as cleanup:
        writer = production.actor(
            "http-workload",
            "http-workload",
            ["writer", run, "512", "262144"],
            directory / "writer.log",
        )
        cleanup.callback(
            production.stop_actor,
            "http-workload",
            writer,
            stop_root / ("stop-writer-" + run),
        )
        reader = production.actor(
            "http-workload",
            "http-workload",
            ["reader", seed, run],
            directory / "reader.log",
        )
        cleanup.callback(
            production.stop_actor,
            "http-workload",
            reader,
            stop_root / ("stop-reader-" + run),
        )
        result = recover_filers(directory, stop_root, run, seed, before, writer, reader)
    http.lab.save(directory / "result.json", result)
    http.lab.save(directory / "status.json", {"passed": True})
    print(json.dumps({"passed": True, "evidence": str(directory)}))


def recover_filers(directory, stop_root, run, seed, before, writer, reader):
    injected = restored = False
    try:
        journal = stop_root / "journals" / (run + ".jsonl")

        def counts():
            return production.progress(
                journal,
                directory / "reader.log",
                run,
                seed,
                "http",
                (writer, reader),
            )

        def reaches(required_acks, required_cycles):
            acks, cycles = counts()
            return acks >= required_acks and cycles >= required_cycles

        production.wait_for(lambda: reaches(5, 1))
        started = time.monotonic()
        injected = True
        http.lab.command("kill", "--signal", "SIGKILL", "filer0", "filer1")
        killed = {role: production.inspect(role) for role in ("filer0", "filer1")}
        http.lab.save(directory / "killed.json", killed)
        production.fault_admission("killed", before=before, observed=killed)
        time.sleep(10)
        http.lab.command("up", "-d", "--wait", "filer0", "filer1")
        restored = True
        count, reads = counts()
        production.wait_for(lambda: reaches(count + 5, reads + 3))
        recovered_s = time.monotonic() - started
        (stop_root / ("stop-writer-" + run)).touch()
        if writer.wait(timeout=30):
            raise RuntimeError("Writer failed; preserve ambiguous outcomes")
        (stop_root / ("stop-reader-" + run)).touch()
        if reader.wait(timeout=30):
            raise RuntimeError("Reader failed; preserve incorrect result")
        verified = http.lab.audit(directory)
        after = {role: production.inspect(role) for role in before}
        http.lab.save(directory / "after.json", after)
        production.fault_admission("recovered", before=before, observed=after)
        return {
            "run": run,
            "fault": "both filers SIGKILL",
            "held_s": 10,
            "fault_to_resumed_progress_s": recovered_s,
            "input_reloaded": False,
            "verified": verified,
        }
    finally:
        if injected and not restored:
            http.lab.command("up", "-d", "--wait", "filer0", "filer1")


if __name__ == "__main__":
    main()
