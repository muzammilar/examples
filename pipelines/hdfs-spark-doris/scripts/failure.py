"""Prove an active Spark task, hold one owned role down, then verify recovery."""

import json
import os
import subprocess
import time
import lab
import phase_evidence


def rest(path):
    script = (
        "import urllib.request; print(urllib.request.urlopen("
        + repr("http://orders:4040/api/v1" + path)
        + ",timeout=2).read().decode())"
    )
    try:
        return json.loads(
            lab.compose("exec", "-T", "master", "python3", "-c", script, timeout=10)
        )
    except (subprocess.SubprocessError, ValueError):
        return None


def exercise(path, mode):
    phase_evidence.checker()
    if mode not in ("executor-failure", "datanode-failure"):
        raise ValueError("Unknown fault phase")
    batch = "executor" if mode == "executor-failure" else "datanode"
    exists = subprocess.run(
        [
            *lab.COMPOSE,
            "exec",
            "-T",
            "namenode",
            "hdfs",
            "dfs",
            "-test",
            "-e",
            "/lab/published/" + batch,
        ],
        capture_output=True,
    )
    if exists.returncode == 0:
        raise ValueError(
            "Fault batch already exists; refusing a false replay qualification"
        )
    if exists.returncode != 1:
        raise RuntimeError("HDFS fault-batch existence is unknown")
    name = lab.PROJECT + "-fault-driver-" + str(time.time_ns())
    victim = None
    native_proof = None
    primary_error = None
    started = time.monotonic()
    with (path / "driver.log").open("x") as log:
        child = subprocess.Popen(
            [
                *lab.COMPOSE,
                "run",
                "--name",
                name,
                "--use-aliases",
                "orders",
                "join",
                batch,
            ],
            cwd=lab.ROOT,
            stdout=log,
            stderr=subprocess.STDOUT,
        )
        try:
            deadline = time.monotonic() + 150
            while child.poll() is None and time.monotonic() < deadline:
                apps = rest("/applications")
                if apps:
                    jobs = rest(
                        "/applications/" + apps[0]["id"] + "/jobs?status=running"
                    )
                    executors = rest("/applications/" + apps[0]["id"] + "/executors")
                    native_proof = phase_evidence.check(
                        "fault-active",
                        request=dict(
                            phase=mode,
                            applications=apps,
                            jobs=jobs,
                            executors=executors,
                        ),
                    )
                    if native_proof is not None:
                        native_proof["observed_ns"] = time.time_ns()
                        bindings = {}
                        role = phase_evidence.check(
                            "fault-victim",
                            request=dict(
                                phase=mode, task_proof=native_proof, bindings=bindings
                            ),
                        )
                        if role is None:
                            # Resolve only from the two existing owned workers.
                            for worker in ("worker1", "worker2"):
                                identifier = lab.compose(
                                    "ps", "--quiet", worker
                                ).strip()
                                row = lab.owned(identifier, worker)
                                bindings[worker] = [
                                    network["IPAddress"]
                                    for network in row["NetworkSettings"][
                                        "Networks"
                                    ].values()
                                ]
                            role = phase_evidence.check(
                                "fault-victim",
                                request=dict(
                                    phase=mode,
                                    task_proof=native_proof,
                                    bindings=bindings,
                                ),
                            )
                        victim = role
                        identifier = lab.compose("ps", "--quiet", victim).strip()
                        if len(identifier) != 64 or any(
                            c not in "0123456789abcdef" for c in identifier
                        ):
                            raise ValueError(
                                "Expected one full fault victim container ID"
                            )
                        before = lab.owned(identifier, victim)
                        if before["Id"] != identifier:
                            raise ValueError("Inspected fault victim ID differs")
                        lab.save(
                            path / "victim-before-kill-cgroups.json",
                            lab.counters(identifier),
                        )
                        killed = time.monotonic()
                        lab.save(
                            path / "fault-intent.json",
                            dict(
                                role=victim,
                                container_id=identifier,
                                before=before["State"],
                                task_proof=native_proof,
                            ),
                        )
                        directory = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
                        try:
                            os.fsync(directory)
                        finally:
                            os.close(directory)
                        lab.output("docker", "kill", "--signal", "SIGKILL", identifier)
                        dead = lab.owned(identifier, victim)
                        lab.save(path / "fault-observed.json", dead)
                        if dead["Id"] != identifier:
                            raise ValueError("Post-kill victim ID differs")
                        phase_evidence.check(
                            "fault-killed",
                            request=dict(before=before["State"], killed=dead["State"]),
                        )
                        lab.save(
                            path / "fault.json",
                            dict(
                                role=victim,
                                before=before["State"],
                                killed=dead["State"],
                                task_proof=native_proof,
                                held_s=15,
                            ),
                        )
                        # A fresh independent reader checks the acknowledged older batch
                        # while Spark keeps writing and the fault remains in place.
                        lab.actor(path, "parquet-verifier", ["baseline"], timeout=60)
                        time.sleep(max(0, 15 - (time.monotonic() - killed)))
                        (path / "degraded-hdfs-report.log").write_text(
                            lab.hdfs("dfsadmin", "-report")
                        )
                        if (
                            victim == "dn1"
                            and "Live datanodes (2)"
                            not in (path / "degraded-hdfs-report.log").read_text()
                        ):
                            raise ValueError(
                                "NameNode did not observe the sustained DataNode outage"
                            )
                        lab.compose("start", victim)
                        lab.save(
                            path / "restored.json",
                            dict(
                                role=victim,
                                fault_to_restart_command_s=time.monotonic() - killed,
                            ),
                        )
                        break
                time.sleep(0.5)
            if not victim:
                raise RuntimeError("No active task observed; no fault injected")
            code = child.wait(timeout=600)
            driver = lab.owned(name, "orders")
            lab.save(path / "driver-inspect.json", driver)
            if code:
                raise RuntimeError("Faulted job failed; preserve its unpublished stage")
            log_text = (path / "driver.log").read_text()
            # Retain native events before asking the read-only checker to admit
            # the exact selected application's executor-loss evidence.
            events = lab.hdfs("dfs", "-cat", "/lab/events/*")
            (path / "spark-events.jsonl").write_text(events)
            failed_tasks = phase_evidence.check(
                "fault-complete",
                request=dict(
                    phase=mode,
                    task_proof=native_proof,
                    victim=victim,
                    bindings=bindings,
                    before=before["State"],
                    killed=dead["State"],
                    driver_exit=code,
                    driver_state=driver["State"],
                    driver_log=log_text,
                    events=events,
                ),
            )
            lab.save(
                path / "recovery.json",
                dict(
                    passed=True,
                    batch=batch,
                    wall_s=time.monotonic() - started,
                    failed_tasks=failed_tasks,
                    publication_verified=True,
                ),
            )
            lab.output("docker", "rm", name)
            return batch
        except BaseException as error:
            primary_error = error
            raise
        finally:
            cleanup_errors = []
            if victim:
                try:
                    lab.compose("start", victim)
                except BaseException as error:
                    cleanup_errors.append(error)
            try:
                if child.poll() is None:
                    # Stop only this example's driver; don't leave an unobserved writer.
                    lab.owned(name, "orders")
                    lab.output("docker", "stop", "--time", "20", name)
                    child.wait(timeout=45)
            except BaseException as error:
                cleanup_errors.append(error)
            if cleanup_errors:
                notes = [repr(error) for error in cleanup_errors]
                try:
                    lab.save(path / "cleanup-error.json", dict(errors=notes))
                except BaseException as error:
                    notes.append("Could not retain cleanup errors: " + repr(error))
                original = primary_error or cleanup_errors[0]
                if hasattr(original, "add_note"):
                    original.add_note("Fault cleanup also failed: " + "; ".join(notes))
                if primary_error is None:
                    raise original
