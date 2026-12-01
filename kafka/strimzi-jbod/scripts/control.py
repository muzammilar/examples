"""Serial Kafka operations with external witnesses and native recovery checks."""

import fcntl
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time
import uuid

import cluster as lab
import report
import resources

BOOTSTRAP = "kafka-kafka-bootstrap:9092"


def partitions(text):
    return report.native_topology("partitions", text=text)


def embedded_json(text):
    return report.native_topology("embedded-json", text=text)


def identities(require_complete=True):
    pods = lab.json_kube(
        "get", "pods", "-l", "strimzi.io/name=kafka-kafka", "-o", "json"
    )["items"]
    result = {}
    for pod in pods:
        statuses = [
            s
            for s in pod.get("status", {}).get("containerStatuses", [])
            if s["name"] == "kafka"
        ]
        if not statuses or not statuses[0].get("containerID"):
            if require_complete:
                raise RuntimeError("Kafka container identity is unavailable")
            continue
        s = statuses[0]
        result[pod["metadata"]["name"]] = {
            "uid": pod["metadata"]["uid"],
            "node": pod["spec"]["nodeName"],
            "container": s["containerID"].removeprefix("containerd://"),
            "restarts": s["restartCount"],
            "ready": s["ready"],
        }
    if require_complete and len(result) != 6:
        raise RuntimeError(
            "expected exactly three dedicated controllers and three brokers"
        )
    return result


def cli(tool, *args, pod=None, timeout=90):
    if pod is None:
        candidates = [
            n for n, s in identities(False).items() if "-brokers-" in n and s["ready"]
        ]
        if not candidates:
            raise RuntimeError("no healthy broker for native inspection")
        pod = sorted(candidates)[-1]
    return lab.call(
        lab.KUBE
        + [
            "exec",
            pod,
            "-c",
            "kafka",
            "--",
            "/opt/kafka/bin/" + tool,
            "--bootstrap-server",
            BOOTSTRAP,
        ]
        + list(args),
        timeout=timeout,
    )


def topics():
    return [
        json.loads(p.read_text())["topic"]
        for p in sorted(lab.WITNESS.glob("*/case.json"))
    ]


def native():
    ids = identities(False)
    if len(ids) != 6 or not all(s["ready"] for s in ids.values()):
        return {"time": time.time(), "identities": ids, "transitional": True}
    description = cli("kafka-topics.sh", "--describe")
    rows = partitions(description)
    owned = set(topics())
    ours = [r for r in rows if r["topic"] in owned]
    quorum = cli("kafka-metadata-quorum.sh", "describe", "--status")
    logs = embedded_json(
        cli("kafka-log-dirs.sh", "--describe", "--broker-list", "3,4,5")
    )
    ids = identities()
    return {
        "time": time.time(),
        "partitions": ours,
        "description": description,
        "quorum": quorum,
        "log_dirs": logs,
        "identities": ids,
    }


def healthy(snapshot):
    if snapshot.get("transitional"):
        return False
    return report.native_topology(
        "jbod-healthy", snapshot=snapshot, topics=topics(), cluster=lab.CLUSTER
    )


def complete_job(actor, root, timeout=300):
    def completed():
        job = lab.json_kube("get", "job", actor["job"], "-o", "json")
        status = job.get("status", {})
        if status.get("failed", 0) or any(
            c["type"] == "Failed" and c["status"] == "True"
            for c in status.get("conditions", [])
        ):
            raise RuntimeError("workload Job failed: " + actor["job"])
        return status.get("succeeded", 0) == 1

    lab.wait(completed, "workload Job completion: " + actor["job"], timeout)
    text = lab.call(lab.KUBE + ["logs", actor["pod"], "-c", actor["role"]])
    (root / (actor["job"] + ".log")).write_text(text)


def diagnostic_state(proof, case, *, expected_sha=None):
    try:
        return report.native_topology(
            "jbod-diagnostic-state", expected_sha=expected_sha, proof=proof, run_id=case
        )
    except ValueError as error:
        raise RuntimeError(str(error)) from error


def diagnose_history(case, *, expected_sha=None):
    output = lab.RESULTS / "cases" / case / "diagnoses" / uuid.uuid4().hex
    actor = lab.job("verify", case, output, mode="diagnose", expected_sha=expected_sha)
    lab.save(output / "job.json", actor)
    complete_job(actor, output, 600)
    return output, json.loads((output / "diagnosis.json").read_text())


def freeze_failed_history(case):
    _, reporter_sha = report.require_reporter()
    root = lab.RESULTS / "cases" / case
    if not (root / "failure.json").exists() or (root / "result.json").exists():
        raise RuntimeError(
            "only an explicitly failed history may get a failed-state baseline"
        )
    for role in ["producer", "reader"]:
        job = lab.json_kube("get", "job", role + "-" + case[:16], "-o", "json")
        status = job.get("status", {})
        if status.get("active", 0) or not (
            status.get("failed", 0) or status.get("succeeded", 0)
        ):
            raise RuntimeError("failed-history workload has not terminated")
    if not healthy(native()):
        raise RuntimeError("native repair must finish before freezing a failed state")
    first_path, first = diagnose_history(case, expected_sha=reporter_sha)
    second_path, second = diagnose_history(case, expected_sha=reporter_sha)
    state = diagnostic_state(first, case, expected_sha=reporter_sha)
    if diagnostic_state(second, case, expected_sha=reporter_sha) != state:
        raise RuntimeError("independent full scans disagree on failed physical state")
    lab.save(
        root / "known-failure-baseline.json",
        {
            "original_status": "failed",
            "time": time.time(),
            "reason": "Observed extra physical copies among ambiguous sends; original strict test remains failed",
            "first_diagnosis": str(first_path),
            "second_diagnosis": str(second_path),
            "state": state,
        },
    )
    print(
        "Recorded FAILED history state; this is not a passing test: " + case, flush=True
    )


class Experiment:
    def __init__(self, scenario):
        _, self.reporter_sha = report.require_reporter()
        self.id = uuid.uuid4().hex
        self.root = lab.RESULTS / "cases" / self.id
        self.root.mkdir(parents=True)
        self.witness = lab.WITNESS / self.id
        self.witness.mkdir()
        self.scenario = scenario
        self.actors = []
        self.phases = []
        self.restore = None
        self.recorder = resources.Recorder(self.root)
        count = int(os.environ.get("COUNT", "1000000"))
        if not 1 <= count <= 2_000_000:
            raise ValueError("COUNT must be 1..2000000")
        self.plan = {
            "format_version": 1,
            "run_id": self.id,
            "topic": "orders-" + self.id,
            "bootstrap_servers": BOOTSTRAP,
            "minimum_messages": count,
            "warmup_messages": max(1, count // 2),
            "live_rate": int(os.environ.get("LIVE_RATE", "1000")),
            "burst_rate": int(os.environ.get("BURST_RATE", "0")),
            "duration_seconds": int(os.environ.get("DURATION_SECONDS", "1800")),
            "delivery_timeout_ms": int(os.environ.get("DELIVERY_TIMEOUT_MS", "300000")),
            "partitions": 6,
            "group_id": "reader-" + self.id,
        }
        lab.save(self.witness / "case.json", self.plan)
        lab.save(
            self.root / "setup.json",
            {
                "scenario": scenario,
                "started": time.time(),
                "owner": lab.owner(),
                "build": json.loads((lab.STATE / "build-images.json").read_text()),
                "order_history_reporter_sha256": self.reporter_sha,
            },
        )

    def phase(self, name, **extra):
        entry = {"phase": name, "time": time.time(), **extra}
        self.phases.append(entry)
        lab.save(self.root / "phases.json", self.phases, replace=True)
        print(json.dumps(entry), flush=True)

    def check_actors(self):
        if hasattr(self, "recorder"):
            self.recorder.check()
        for actor in self.actors:
            data = lab.json_kube("get", "pod", actor["pod"], "-o", "json")
            for s in data.get("status", {}).get("containerStatuses", []):
                exited = s.get("state", {}).get("terminated")
                if exited and exited["exitCode"] != 0:
                    raise RuntimeError(f"{actor['role']} exited: {exited}")
            if (self.witness / "failure.json").exists():
                raise RuntimeError((self.witness / "failure.json").read_text())

    def progress(self):
        self.check_actors()
        values = []
        for name in ["producer-progress.json", "reader-progress.json"]:
            path = self.witness / name
            if not path.exists():
                return None
            values.append(json.loads(path.read_text()))
        self.process_evidence("progress", after=values, run_id=self.id, now=time.time())
        return values

    def live_progress(self, seconds=10):
        before = lab.wait(self.progress, "live workload checkpoint", 60)
        time.sleep(seconds)
        after = self.progress()
        if after is None:
            raise RuntimeError("independent writer or reader progress disappeared")
        self.process_evidence("window", before=before, after=after, run_id=self.id)
        lab.save(
            self.root / ("progress-" + str(time.time_ns()) + ".json"),
            {"before": before, "after": after},
        )

    def repaired(self, timeout=600):
        def check():
            self.check_actors()
            snapshot = native()
            lab.save(self.root / ("native-" + str(time.time_ns()) + ".json"), snapshot)
            if not healthy(snapshot):
                return None
            identities_path = lab.RESULTS / "native-identities.json"
            observed = dict(
                re.findall(
                    r"Topic:\s*(\S+)\s+TopicId:\s*(\S+)\s+PartitionCount:",
                    snapshot["description"],
                )
            )
            cluster_id = re.search(
                r"^ClusterId:\s*(\S+)$", snapshot["quorum"], re.MULTILINE
            )
            if not cluster_id or not set(topics()).issubset(observed):
                raise RuntimeError("native cluster or topic identities are incomplete")
            old = (
                json.loads(identities_path.read_text())
                if identities_path.exists()
                else {"cluster_id": cluster_id[1], "topics": {}}
            )
            if old["cluster_id"] != cluster_id[1] or any(
                observed.get(t) != identity for t, identity in old["topics"].items()
            ):
                raise RuntimeError("retained cluster or topic identity changed")
            old["topics"].update({t: observed[t] for t in topics()})
            lab.save(identities_path, old, replace=True)
            return snapshot

        return lab.wait(check, "native ISR and all-broker log recovery", timeout)

    def complete_job(self, actor, timeout=300):
        complete_job(actor, self.root, timeout)

    def process_evidence(self, mode, **fields):
        return report.native_topology(
            "jbod-process-" + mode, expected_sha=self.reporter_sha, **fields
        )

    def crash(self, target):
        before = identities()
        old = before[target]
        incident = {"before": before, "target": target}
        node = lab.docker_node(old["node"])
        inspection = json.loads(
            lab.call(
                ["docker", "exec", node["Id"], "crictl", "inspect", old["container"]]
            )
        )
        lab.save(self.root / "crash-before.json", {"pods": before, "cri": inspection})
        pid = self.process_evidence("pid", inspection=inspection, **incident)
        cgroup = lab.call(["docker", "exec", node["Id"], "cat", f"/proc/{pid}/cgroup"])
        (self.root / "crash-cgroup.txt").write_text(cgroup)
        self.process_evidence("cgroup", cgroup=cgroup, **incident)
        self.phase("fault", target=target, container=old["container"], pid=pid)
        # Container identity stays stable if the observed PID is recycled.
        lab.call(
            [
                "docker",
                "exec",
                node["Id"],
                "ctr",
                "--namespace",
                "k8s.io",
                "tasks",
                "kill",
                "--signal",
                "SIGKILL",
                old["container"],
            ]
        )

        def exited():
            records = json.loads(
                lab.call(
                    ["docker", "exec", node["Id"], "crictl", "ps", "-a", "-o", "json"]
                )
            )
            lab.save(self.root / ("cri-" + str(time.time_ns()) + ".json"), records)
            return self.process_evidence("exited", records=records, **incident)

        lab.wait(exited, "positive old process fencing", 60)

        def replaced():
            current = identities(False)
            return (
                current
                if self.process_evidence("restarted", after=current, **incident)
                else None
            )

        after = lab.wait(replaced, "native container restart", 240)
        lab.save(self.root / "crash-after.json", after)
        self.phase("process-restarted", target=target)

    def native_json_file(self, value, pod):
        path = "/tmp/lab-" + uuid.uuid4().hex + ".json"
        lab.call(
            lab.KUBE
            + [
                "exec",
                "-i",
                pod,
                "-c",
                "kafka",
                "--",
                "sh",
                "-ec",
                'umask 077; cat > "$1"',
                "lab",
                path,
            ],
            input_text=json.dumps(value),
        )
        return path

    def reassign(self, entries, pod):
        value = {"version": 1, "partitions": entries}
        path = self.native_json_file(value, pod)
        text = cli(
            "kafka-reassign-partitions.sh",
            "--execute",
            "--reassignment-json-file",
            path,
            pod=pod,
        )
        lab.save(
            self.root / ("reassignment-" + str(time.time_ns()) + ".json"),
            {"request": value, "response": text},
        )
        return path

    def disk_evidence(self, mode, **fields):
        return report.native_topology(
            "jbod-disk-" + mode, expected_sha=self.reporter_sha, **fields
        )

    def disk_failure(self, snapshot):
        before = snapshot["identities"]
        pool = lab.json_kube("get", "kafkanodepool", "brokers", "-o", "json")
        volume_ids = {v["id"] for v in pool["spec"]["storage"]["volumes"]}
        if volume_ids == {0}:
            self.phase("add-log-directory")
            lab.call(lab.KUBE + ["apply", "-f", "manifests/kafka-two-disks.yaml"])

            def rolled():
                current = identities(False)
                return len(current) == 6 and all(
                    current[n]["uid"] != before[n]["uid"] and current[n]["ready"]
                    for n in before
                    if "-brokers-" in n
                )

            lab.wait(
                rolled, "all broker Pods reconcile added ephemeral log directory", 600
            )
            snapshot = self.repaired()
            after = snapshot["identities"]
            if any(
                before[n]["uid"] != after[n]["uid"]
                for n in before
                if "-controllers-" in n
            ):
                raise RuntimeError(
                    "controller unexpectedly recreated during broker storage change"
                )
        elif volume_ids == {0, 1}:
            self.phase("reuse-two-log-directories")
        else:
            raise RuntimeError("unexpected JBOD storage; no mutation authorized")
        topic = self.plan["topic"]
        target = self.disk_evidence("plan", snapshot=snapshot, topic=topic)
        leader, pod, directory = target["broker"], target["pod"], target["directory"]
        config = lab.call(
            lab.KUBE
            + ["exec", pod, "-c", "kafka", "--", "cat", "/tmp/strimzi.properties"]
        )
        metadata = self.disk_evidence("metadata", text=config)
        lab.save(
            self.root / "disk-metadata-location.json",
            {"directory": directory, "metadata_log_dir": metadata},
        )
        self.phase("move-replicas-to-log-directory")
        self.reassign(target["entries"], pod)

        lab.wait(
            lambda: self.disk_evidence(
                "moved", snapshot=self.repaired(), broker=leader, topic=topic
            ),
            "native replica movement onto selected disk",
            300,
        )
        self.live_progress()
        text = lab.call(
            lab.KUBE
            + [
                "exec",
                pod,
                "-c",
                "kafka",
                "--",
                "find",
                directory,
                "-type",
                "d",
                "-printf",
                "%m %p\n",
            ]
        )
        modes = self.disk_evidence("restore-modes", text=text, broker=leader)
        lab.save(self.root / "disk-original-modes.json", modes)

        def restore():
            for mode, path in modes:
                lab.call(
                    lab.KUBE + ["exec", pod, "-c", "kafka", "--", "chmod", mode, path]
                )

        self.restore = restore
        self.phase(
            "fault",
            target=pod,
            log_directory=directory,
            kind="directory write permission denied",
        )
        lab.call(
            lab.KUBE
            + [
                "exec",
                pod,
                "-c",
                "kafka",
                "--",
                "find",
                directory,
                "-type",
                "d",
                "-exec",
                "chmod",
                "a-w",
                "{}",
                "+",
            ]
        )

        def offline():
            state = native()
            lab.save(
                self.root / ("disk-offline-" + str(time.time_ns()) + ".json"), state
            )
            return self.disk_evidence(
                "offline", snapshot=state, broker=leader, topic=topic
            )

        lab.wait(offline, "fresh native offline log-directory and ISR loss", 180)
        self.phase("disk-offline-confirmed")
        self.live_progress(30)
        restore()
        self.restore = None
        self.phase("restore-permissions")
        self.crash(pod)
        self.repaired()
        # Prefer the repaired broker for all retained histories; the replay must
        # fetch complete bodies from this member, rather than a surviving leader.
        preferred = self.disk_evidence("preferred", snapshot=native(), broker=leader)
        self.reassign(preferred["partitions"], pod)
        self.repaired()
        election = self.native_json_file(preferred["election"], pod)
        response = cli(
            "kafka-leader-election.sh",
            "--election-type",
            "preferred",
            "--path-to-json-file",
            election,
            pod=pod,
        )
        lab.save(
            self.root / "repaired-leader-election.json",
            {"target": leader, "response": response},
        )
        lab.wait(
            lambda: self.disk_evidence(
                "leaders",
                snapshot=native(),
                broker=leader,
                election=preferred["election"],
            ),
            "repaired member leads every retained partition",
            180,
        )
        self.phase("repaired-broker-serving", broker=leader)

    def replay(self):
        _, reporter_sha = report.require_reporter()
        proofs = []
        for source in sorted(lab.WITNESS.glob("*/case.json")):
            if not (source.parent / "producer.json").exists():
                failure = lab.RESULTS / "cases" / source.parent.name / "failure.json"
                if (
                    not failure.exists()
                    or not (source.parent / "producer.jsonl.gz").exists()
                ):
                    raise RuntimeError(
                        "incomplete undiagnosed producer witness: " + str(source)
                    )
                terminal = lab.json_kube(
                    "get", "job", "producer-" + source.parent.name[:16], "-o", "json"
                )
                if not terminal.get("status", {}).get("failed", 0):
                    raise RuntimeError(
                        "partial producer witness lacks native failed Job proof"
                    )
                # Unmatched durable intents stay ambiguous; replay never invents
                # acknowledgements from their observed bodies.
            output = lab.RESULTS / "cases" / source.parent.name / "replays" / self.id
            baseline_path = (
                lab.RESULTS
                / "cases"
                / source.parent.name
                / "known-failure-baseline.json"
            )
            baseline = (
                json.loads(baseline_path.read_text())
                if baseline_path.exists()
                else None
            )
            actor = lab.job(
                "verify",
                source.parent.name,
                output,
                mode="diagnose" if baseline else "verify",
                expected_sha=reporter_sha,
            )
            lab.save(output / "job.json", actor)
            self.complete_job(actor, 600)
            proof = json.loads(
                (
                    output / ("diagnosis.json" if baseline else "verification.json")
                ).read_text()
            )
            if baseline:
                current = diagnostic_state(
                    proof, source.parent.name, expected_sha=reporter_sha
                )
                if (
                    baseline.get("original_status") != "failed"
                    or json.dumps(current, sort_keys=True)
                    != json.dumps(baseline["state"], sort_keys=True)
                ):
                    raise RuntimeError(
                        "known FAILED history changed; do not overwrite its baseline"
                    )
                print(
                    "Historical test remains FAILED; exact physical state unchanged: "
                    + source.parent.name,
                    flush=True,
                )
            elif (
                proof.get("strict_verification") is not True
                or proof["acknowledged_loss"]
                or proof["corruption"]
                or proof["acknowledged"] != proof["observed_acknowledged"]
            ):
                raise RuntimeError(
                    "native replay violated acknowledged message contract"
                )
            proofs.append(
                {
                    "source": source.parent.name,
                    "path": str(output),
                    "result": proof,
                    "historical_status": "failed"
                    if baseline
                    else "strict_replay_passed",
                }
            )
        return proofs

    def execute(self):
        self.recorder.start()
        self.phase("bootstrap")
        source_files = [
            lab.ROOT / n
            for n in [
                "Makefile",
                'scripts/cluster.py',
                'scripts/control.py',
                'scripts/report.py',
                'scripts/resources.py',
            ]
        ]
        source_files += sorted((lab.ROOT / "manifests").glob("*.yaml"))
        source_files += [
            lab.ROOT / "order-history-report" / name
            for name in report.REPORT_SOURCES
        ]
        hashes = {}
        for source in source_files:
            relative = source.relative_to(lab.ROOT)
            target = self.root / "sources" / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            content = source.read_bytes()
            target.write_bytes(content)
            hashes[str(relative)] = hashlib.sha256(content).hexdigest()
        lab.save(self.root / "controller-sources.json", hashes)
        topic = {
            "apiVersion": "kafka.strimzi.io/v1",
            "kind": "KafkaTopic",
            "metadata": {
                "name": self.plan["topic"],
                "namespace": lab.NAMESPACE,
                "labels": {
                    "strimzi.io/cluster": "kafka",
                    lab.LABEL: lab.owner()["owner"],
                },
            },
            "spec": {
                "partitions": 6,
                "replicas": 3,
                "config": {
                    "min.insync.replicas": 2,
                    "retention.ms": -1,
                    "segment.bytes": 1048576,
                    "segment.ms": 5000,
                    "segment.jitter.ms": 0,
                },
            },
        }
        lab.call(lab.KUBE + ["create", "-f", "-"], input_text=json.dumps(topic))
        lab.call(
            lab.KUBE
            + [
                "wait",
                "kafkatopic/" + self.plan["topic"],
                "--for=condition=Ready",
                "--timeout=180s",
            ],
            timeout=200,
        )
        self.repaired()
        self.actors.append(lab.job("reader", self.id, expected_sha=self.reporter_sha))
        self.actors.append(lab.job("producer", self.id, expected_sha=self.reporter_sha))
        lab.save(self.root / "actors.json", self.actors)

        def warm():
            value = self.progress()
            return (
                value
                and value[0]["acknowledged"] >= self.plan["warmup_messages"]
                and value[1]["unique_messages"] >= self.plan["warmup_messages"] // 2
            )

        lab.wait(warm, "half-dataset warmup with independent reader", 600)
        self.phase("baseline")
        self.live_progress()
        snapshot = self.repaired()
        if self.scenario == "broker-crash":
            leader = next(
                r["leader"]
                for r in snapshot["partitions"]
                if r["topic"] == self.plan["topic"] and r["partition"] == 0
            )
            self.crash("kafka-brokers-" + str(leader))
        elif self.scenario == "controller-crash":
            leader = int(re.search(r"LeaderId:\s*(\d+)", snapshot["quorum"])[1])
            self.crash("kafka-controllers-" + str(leader))
        elif self.scenario == "disk-failure":
            self.disk_failure(snapshot)
        self.phase("native-recovery")
        self.repaired()
        self.live_progress()
        self.phase("recovered")
        (self.witness / "finish-producer").touch(exist_ok=False)
        producer = next(a for a in self.actors if a["role"] == "producer")
        self.complete_job(producer, 600)
        summary = json.loads((self.witness / "producer.json").read_text())
        if summary["acknowledged"] < self.plan["minimum_messages"] or summary.get(
            "aborted"
        ):
            raise RuntimeError("minimum acknowledged workload not reached")

        def caught_up():
            self.check_actors()
            p = json.loads((self.witness / "reader-progress.json").read_text())
            return p["unique_messages"] >= summary["acknowledged"]

        lab.wait(caught_up, "live consumer final catch-up", 300)
        proofs = self.replay()
        self.check_actors()
        (self.witness / "stop-reader").touch(exist_ok=False)
        self.complete_job(next(a for a in self.actors if a["role"] == "reader"))
        self.repaired()
        offsets = cli(
            "kafka-consumer-groups.sh", "--describe", "--group", self.plan["group_id"]
        )
        (self.root / "native-final-group-offsets.txt").write_text(offsets)
        matched = {}
        for line in offsets.splitlines():
            fields = line.split()
            if (
                len(fields) >= 6
                and fields[0] == self.plan["group_id"]
                and fields[1] == self.plan["topic"]
            ):
                p, committed, end, lag = map(int, fields[2:6])
                if committed != end or lag != 0 or p in matched:
                    raise RuntimeError(
                        "consumer native committed offsets have not caught up"
                    )
                matched[p] = end
        final_reader = json.loads((self.witness / "reader.json").read_text())
        if set(matched) != set(range(6)) or any(
            final_reader["offsets"].get(str(p)) != end for p, end in matched.items()
        ):
            raise RuntimeError("consumer final offsets differ from native group")
        self.recorder.stop()
        lab.save(
            self.root / "resource-summary.json",
            resources.summarize(
                self.root / "resources.jsonl.gz", expected_sha=self.reporter_sha
            ),
        )
        self.phase("complete")
        measurements = report.reconcile(
            self.witness, self.plan, self.phases, expected_sha=self.reporter_sha
        )
        lab.save(self.root / "measurements.json", measurements)
        lab.save(
            self.root / "result.json",
            {
                "status": "passed",
                "producer": summary,
                "proofs": proofs,
                "reader": json.loads((self.witness / "reader.json").read_text()),
            },
        )

    def diagnostics(self, error):
        try:
            self.recorder.stop()
        except RuntimeError as detail:
            lab.save(
                self.root / "resource-recorder-failure.json", {"error": str(detail)}
            )
        lab.save(
            self.root / "failure.json", {"time": time.time(), "error": repr(error)}
        )
        if self.restore is not None:
            try:
                self.restore()
            except RuntimeError as detail:
                lab.save(
                    self.root / "fault-restore-failure.json", {"error": str(detail)}
                )
        for name in ["abort-producer", "abort-reader"]:
            (self.witness / name).touch(exist_ok=True)
        for name, arguments in [
            ("pods", ["get", "pods", "-o", "json"]),
            ("events", ["get", "events", "-o", "json"]),
            ("kafka", ["get", "kafka", "kafka", "-o", "json"]),
        ]:
            try:
                text = lab.call(lab.KUBE + arguments, timeout=30)
                (self.root / (name + "-failure.json")).write_text(text)
            except (RuntimeError, subprocess.TimeoutExpired) as detail:
                (self.root / (name + "-diagnostic-error.txt")).write_text(str(detail))
        for actor in self.actors:
            try:
                text = lab.call(
                    lab.KUBE + ["logs", actor["pod"], "-c", actor["role"]], timeout=30
                )
                (self.root / (actor["job"] + "-failure.log")).write_text(text)
            except (RuntimeError, subprocess.TimeoutExpired) as detail:
                (self.root / (actor["job"] + "-diagnostic-error.txt")).write_text(
                    str(detail)
                )


def check_retirement_image(image, expected_id, reporter_sha):
    inspections = json.loads(lab.call(["docker", "image", "inspect", image]))
    references = lab.call(
        [
            "docker",
            "ps",
            "-a",
            "--filter",
            "ancestor=" + image,
            "--format",
            "{{.ID}}",
        ]
    ).split()
    lab.owner_decision(
        "jbod-retirement-image",
        expected_sha=reporter_sha,
        id=expected_id,
        rows=inspections,
        references=references,
    )


def teardown(action):
    _, reporter_sha = report.require_reporter()

    def config_digest():
        return lab.owner_decision(
            "sealed-file-digest", expected_sha=reporter_sha, path=str(lab.CONFIG)
        )

    config = config_digest()
    ownership = lab.owner()
    if action == "down":
        cases = list(lab.WITNESS.glob("*/case.json"))
        for source in cases:
            result = lab.RESULTS / "cases" / source.parent.name / "result.json"
            failed = result.parent / "failure.json"
            if not result.exists() and not failed.exists():
                raise RuntimeError(
                    "incomplete history has no terminal result: " + str(source)
                )
            if not (source.parent / "producer.json").exists() and not failed.exists():
                raise RuntimeError("producer witness is incomplete: " + str(source))
            # Failed histories remain failed. The fresh pre-teardown replay below
            # must independently reconcile their ACKs before storage is removed.
        audit = Experiment.__new__(Experiment)
        audit.id = uuid.uuid4().hex
        audit.root = lab.RESULTS / "teardown" / audit.id
        audit.root.mkdir(parents=True)
        audit.actors = []
        if cases:
            state = native()
            lab.save(audit.root / "native-before-down.json", state)
            if not healthy(state):
                raise RuntimeError("native redundancy is not restored before teardown")
            proofs = audit.replay()
            lab.save(audit.root / "historical-proofs.json", proofs)
        namespace = lab.json_kube("get", "namespace", lab.NAMESPACE, "-o", "json")
        if namespace["metadata"].get("labels", {}).get(lab.LABEL) != ownership["owner"]:
            raise RuntimeError("namespace ownership differs")
        if config_digest() != config:
            raise RuntimeError("private kubeconfig changed before teardown")
        lab.call(
            lab.KUBE
            + [
                "delete",
                "jobs",
                "-l",
                lab.LABEL + "=" + ownership["owner"],
                "--wait=true",
            ],
            timeout=180,
        )
        lab.call(
            lab.KUBE
            + [
                "delete",
                "kafkatopic",
                "-l",
                lab.LABEL + "=" + ownership["owner"],
                "--wait=true",
            ],
            timeout=180,
        )
        lab.call(
            lab.KUBE + ["delete", "kafka", "kafka", "--wait=true", "--timeout=300s"],
            timeout=320,
        )
        lab.call(
            lab.KUBE
            + [
                "delete",
                "kafkanodepool",
                "brokers",
                "controllers",
                "--ignore-not-found",
                "--wait=true",
            ],
            timeout=180,
        )
        lab.call(
            [
                "helm",
                "--kubeconfig",
                str(lab.CONFIG),
                "--kube-context",
                lab.CONTEXT,
                "uninstall",
                "strimzi-operator",
                "--namespace",
                lab.NAMESPACE,
                "--wait",
                "--timeout",
                "180s",
            ],
            timeout=200,
        )
        lab.call(
            lab.KUBE
            + ["delete", "namespace", lab.NAMESPACE, "--wait=true", "--timeout=180s"],
            timeout=200,
        )
        lab.save(
            lab.STATE / "down.json",
            {
                "time": time.time(),
                "owner": ownership["owner"],
                "audit": str(audit.root),
            },
        )
        return
    plan = lab.owner_decision(
        "jbod-retirement-archive",
        expected_sha=reporter_sha,
        root=str(lab.STATE),
        owner=ownership["owner"],
        archived=False,
    )
    down_receipt = (lab.STATE / "down.json").read_bytes()
    if hashlib.sha256(down_receipt).hexdigest() != plan["sha256"]["down.json"]:
        raise RuntimeError("down receipt changed after archive admission")
    receipt = json.loads(down_receipt)
    if receipt["owner"] != ownership["owner"]:
        raise RuntimeError("down receipt belongs to another lab")
    if lab.call(
        lab.KUBE
        + ["get", "namespace", lab.NAMESPACE, "--ignore-not-found", "-o", "name"]
    ).strip():
        raise RuntimeError("example namespace still exists; run down first")
    image_receipt = (lab.STATE / "build-images.json").read_bytes()
    if hashlib.sha256(image_receipt).hexdigest() != plan["sha256"]["build-images.json"]:
        raise RuntimeError("image receipt changed after archive admission")
    images = lab.owner_decision(
        "jbod-retirement-images",
        expected_sha=reporter_sha,
        images=json.loads(image_receipt)["images"],
    )
    for image, expected_id in images.items():
        check_retirement_image(image, expected_id, reporter_sha)
    if config_digest() != config:
        raise RuntimeError("private kubeconfig changed before kind deletion")
    lab.call(
        [
            "kind",
            "delete",
            "cluster",
            "--name",
            lab.CLUSTER,
            "--kubeconfig",
            str(lab.CONFIG),
        ],
        timeout=180,
    )
    remaining = lab.call(
        ["docker", "ps", "-a", "--no-trunc", "--format", "{{.ID}}"]
    ).splitlines()
    if any(node in remaining for node in ownership["nodes"].values()):
        raise RuntimeError("kind node containers remain")
    for image, expected_id in images.items():
        check_retirement_image(image, expected_id, reporter_sha)
        lab.call(["docker", "image", "rm", image])
    archive = lab.STATE / "archives" / ownership["owner"]
    if archive.parent.resolve() != archive.parent:
        raise RuntimeError("archive destination became linked; preserve evidence")
    archive.mkdir(parents=True, exist_ok=False)
    for name in plan["entries"]:
        source = lab.STATE / name
        if source.is_symlink():
            raise RuntimeError("archive input became linked; preserve evidence")
        source.rename(archive / name)
    if lab.owner_decision(
        "jbod-retirement-archive",
        expected_sha=reporter_sha,
        root=str(archive),
        archived=True,
    ) != plan:
        raise RuntimeError("archive evidence changed before publishing cleanup")
    if lab.CONFIG.exists():
        lab.CONFIG.unlink()
    generated = lab.STATE / "kind-config.yaml"
    if generated.exists():
        generated.unlink()
    lab.save(
        archive / "cleanup.json",
        {
            "time": time.time(),
            "cluster_deleted": True,
            "private_kubeconfig_removed": True,
            "owned_workload_images_removed": True,
        },
    )

    checksums = plan["sha256"] | {
        "cleanup.json": report.native_topology(
            "sealed-file-digest",
            expected_sha=reporter_sha,
            path=str(archive / "cleanup.json"),
        )
    }
    lab.save(archive / "checksums.json", checksums)
    print(
        "Archived and hash-verified " + str(len(checksums)) + " files: " + str(archive),
        flush=True,
    )


def remove_added_disks():
    lab.owner()
    plan = lab.json_kube(
        "get",
        "kafkarebalance",
        os.environ.get("REBALANCE", "kafka-jbod-rebalance"),
        "-o",
        "json",
    )
    targets = plan.get("spec", {}).get("moveReplicasOffVolumes", [])
    if (
        plan.get("spec", {}).get("mode") != "remove-disks"
        or {t["brokerId"] for t in targets} != {3, 4, 5}
        or any(t["volumeIds"] != [1] for t in targets)
    ):
        raise RuntimeError(
            "expected a completed removal plan for volume 1 on brokers 3,4,5"
        )
    if not any(
        c["type"] == "Ready" and c["status"] == "True"
        for c in plan.get("status", {}).get("conditions", [])
    ):
        raise RuntimeError("disk removal plan is not Ready")
    state = native()
    if not healthy(state):
        raise RuntimeError("native redundancy is not restored")
    for broker in state["log_dirs"]["brokers"]:
        added = [
            d
            for d in broker["logDirs"]
            if re.fullmatch(r"/var/lib/kafka/data-1/kafka-log[0-9]+", d["logDir"])
        ]
        if len(added) != 1 or added[0]["error"] is not None or added[0]["partitions"]:
            raise RuntimeError(
                "volume 1 still owns data or its native state is unknown; refusing removal"
            )
    lab.save(
        lab.RESULTS / "manual-disk-removals" / (uuid.uuid4().hex + ".json"),
        {"plan": plan, "native": state},
    )
    lab.call(lab.KUBE + ["apply", "-f", "manifests/kafka-one-disk.yaml"])
    lab.call(
        lab.KUBE + ["wait", "kafka/kafka", "--for=condition=Ready", "--timeout=600s"],
        timeout=620,
    )


def main():
    action = sys.argv[1]
    if action in ("down", "kind-down"):
        teardown(action)
        return
    lab.owner()
    if action == "remove-added-disks":
        remove_added_disks()
        return
    if action == "diagnose-history":
        output, proof = diagnose_history(os.environ["CASE_ID"])
        print(json.dumps(proof), flush=True)
        print("Diagnostic only, not a passing verification: " + str(output), flush=True)
        return
    if action == "freeze-failed-history":
        freeze_failed_history(os.environ["CASE_ID"])
        return
    if action == "verify-history":
        audit = Experiment.__new__(Experiment)
        audit.id = uuid.uuid4().hex
        audit.root = lab.RESULTS / "audits" / audit.id
        audit.root.mkdir(parents=True)
        audit.actors = []
        audit.repaired()
        lab.save(audit.root / "proofs.json", audit.replay())
        print("All retained histories verified: " + str(audit.root), flush=True)
        return
    if shutil.disk_usage(lab.ROOT).free < 4 * 1024**3:
        raise RuntimeError("less than 4 GiB host free space; no fault authorized")
    if action not in (
        "correctness",
        "benchmark",
        "broker-crash",
        "controller-crash",
        "disk-failure",
    ):
        raise ValueError("unimplemented action: " + action)
    experiment = Experiment(action)
    try:
        experiment.execute()
    except BaseException as error:
        experiment.diagnostics(error)
        raise


if __name__ == "__main__":
    lab.STATE.mkdir(exist_ok=True)
    with (lab.STATE / "lifecycle.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        main()
