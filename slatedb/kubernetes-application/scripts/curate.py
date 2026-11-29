"""Offline reduction of native witnesses, kubelet samples and backend counters."""

from collections import defaultdict
import json
from pathlib import Path
import statistics

ROOT = Path(__file__).resolve().parents[1]
RESULTS = ROOT / "results"


def load(path):
    return json.loads(path.read_text())


def case_directories(results):
    roots = [results / "cases", *sorted((results / "retired").glob("*/cases"))]
    cases = {}
    paths = set()
    for root in roots:
        for path in sorted(root.glob("*")):
            if not path.is_dir() or not (path / "fixture.json").is_file():
                continue
            resolved = path.resolve()
            if resolved in paths:
                raise ValueError(f"Case path indexed more than once: {path}")
            if path.name in cases:
                raise ValueError(
                    f"Duplicate run ID {path.name}: {cases[path.name]} and {path}"
                )
            paths.add(resolved)
            cases[path.name] = path
    return cases


def counters(text):
    """Parse flat cpu.stat counters without accepting duplicate fields."""
    result = {}
    for line in text.splitlines():
        parts = line.split()
        if not parts:
            continue
        if len(parts) != 2 or parts[0] in result:
            raise ValueError("Malformed or duplicate CPU counter")
        result[parts[0]] = int(parts[1])
    return result


def io_counters(text):
    """Keep major:minor identities; stacked device counters must not be summed."""
    devices = {}
    for line in text.splitlines():
        parts = line.split()
        if not parts:
            continue
        device, *fields = parts
        numbers = device.split(":")
        if (
            len(numbers) != 2
            or not all(part.isascii() and part.isdigit() for part in numbers)
            or device in devices
        ):
            raise ValueError("Malformed or duplicate I/O device identity")
        values = {}
        for field in fields:
            key, separator, value = field.partition("=")
            if not separator or not key or key in values:
                raise ValueError("Malformed or duplicate I/O counter")
            values[key] = int(value)
        devices[device] = values
    return devices


def counter_difference(before, after):
    if before.keys() != after.keys():
        raise ValueError("Counter fields changed inside the observation window")
    delta = {key: after[key] - before[key] for key in before}
    if any(value < 0 for value in delta.values()):
        raise ValueError("Backend counters reset within a verified epoch")
    return delta


def metric_deltas(before, after, seconds):
    result = {}
    for name in ("cpu.stat", "io.stat"):
        texts = [before.get(name), after.get(name)]
        if not all(isinstance(text, str) and text.strip() for text in texts):
            result[name] = {"unavailable": "Counter data missing or empty"}
            continue
        if name == "cpu.stat":
            a, b = (counters(text) for text in texts)
            if a.keys() != b.keys():
                result[name] = {"unavailable": "CPU counter fields changed"}
            else:
                result[name] = counter_difference(a, b)
        else:
            a, b = (io_counters(text) for text in texts)
            if a.keys() != b.keys() or any(
                not a[device] or not b[device] or a[device].keys() != b[device].keys()
                for device in a
            ):
                result[name] = {
                    "unavailable": "I/O device identities or counter fields changed/empty"
                }
            else:
                result[name] = {
                    device: counter_difference(a[device], b[device]) for device in a
                }
    output = {"counters": result}
    if "unavailable" not in result["io.stat"]:
        output["io_per_s"] = {
            device: {key: value / seconds for key, value in values.items()}
            for device, values in result["io.stat"].items()
        }
    return output


def backend_deltas(before, after):
    seconds = (after["at_ns"] - before["at_ns"]) / 1e9
    if seconds <= 0:
        raise ValueError("Non-positive backend observation window")
    result = {"observed_s": seconds, "counter_epoch_verified": False}
    epochs = [before.get("counter_epoch"), after.get("counter_epoch")]
    complete = all(
        isinstance(epoch, dict)
        and all(epoch.get(key) for key in ("pod_uid", "container_id", "started_at"))
        and type(epoch.get("restart_count")) is int
        and epoch["restart_count"] >= 0
        for epoch in epochs
    )
    if not complete:
        reason = "Container counter identity unavailable in historical snapshots"
    elif (
        epochs[0] != epochs[1]
        or before.get("counter_epoch_after_capture") != epochs[0]
        or after.get("counter_epoch_after_capture") != epochs[1]
    ):
        reason = "Container counter epoch changed or was not verified across capture"
    else:
        result["counter_epoch_verified"] = True
        result.update(metric_deltas(before, after, seconds))
        return result
    result["unavailable"] = reason
    result["raw_counters"] = {
        phase: {name: values.get(name) for name in ("cpu.stat", "io.stat")}
        for phase, values in (("before", before), ("after", after))
    }
    return result


def benchmark_matrix(trials):
    cells = defaultdict(list)
    for trial in trials:
        if trial["kind"] != "healthy" or "-volume.max=48" not in trial.get(
            "backend_args", []
        ):
            continue
        if not trial["correctness"]["passed"]:
            continue
        source = trial.get("workload_source_manifest_sha256")
        if source is not None and (
            not isinstance(source, str)
            or len(source) != 64
            or any(char not in "0123456789abcdef" for char in source)
        ):
            raise ValueError("Invalid embedded workload source manifest hash")
        historical = trial["evidence_lifecycle"] if source is None else None
        rate = trial["writer-a"]["acknowledged_keys"] / trial["writer-a"]["duration_s"]
        cells[(source, historical, trial["rows"], trial["batch"])].append(
            (trial["run"], rate)
        )
    matrix = []
    for (source, historical, keys, batch), observations in sorted(
        cells.items(),
        key=lambda item: (item[0][0] or "", item[0][1] or "", item[0][2], item[0][3]),
    ):
        values = [rate for _, rate in observations]
        matrix.append(
            {
                "keys": keys,
                "batch": batch,
                "workload_source_manifest_sha256": source,
                "source_identity": (
                    "verified-embedded-manifest"
                    if source is not None
                    else "historical-unavailable"
                ),
                "historical_lifecycle": historical,
                "runs": [run for run, _ in observations],
                "repeats": len(values),
                "keys_per_s": {
                    "median": statistics.median(values),
                    "min": min(values),
                    "max": max(values),
                },
                "scope": "Native writer elapsed time including durable WAL acknowledgement. Different embedded source hashes are separate groups; historical missing source identity is not backfilled and is isolated by lifecycle, not proof of a common revision. No physical cold-read or cross-system claim.",
            }
        )
    return matrix


def resources(path):
    actors = {}
    errors = 0
    for line in path.read_text().splitlines():
        row = json.loads(line)
        if "error" in row:
            errors += 1
        for pod in row.get("pods", []):
            ref = pod["podRef"]
            actor = actors.setdefault(
                ref["uid"],
                {
                    "name": ref["name"],
                    "cpu_pct_one_core": [],
                    "memory_usage_bytes": [],
                    "working_set_bytes": [],
                },
            )
            for container in pod["containers"]:
                if "usageNanoCores" in container.get("cpu", {}):
                    actor["cpu_pct_one_core"].append(
                        container["cpu"]["usageNanoCores"] / 1e7
                    )
                for metric, key in [
                    ("memory_usage_bytes", "usageBytes"),
                    ("working_set_bytes", "workingSetBytes"),
                ]:
                    if key in container.get("memory", {}):
                        actor[metric].append(container["memory"][key])
    summary = []
    for actor in actors.values():
        summary.append(
            {
                "name": actor["name"],
                **{
                    key: {
                        "samples": len(values),
                        "min": min(values),
                        "max": max(values),
                        "mean": statistics.mean(values),
                    }
                    for key, values in actor.items()
                    if key != "name" and values
                },
            }
        )
    return {
        "actors": summary,
        "sampling_errors": errors,
        "scope": "Per-container kubelet interval estimates; short-lived actors can be missed, so native pre-exit cgroup counters are also included. Not synchronized aggregate peaks.",
    }


def main():
    cases = case_directories(RESULTS)
    trials = []
    for path in sorted(RESULTS.glob("trial-*.json")):
        trial = load(path)
        directory = cases[trial["run"]]
        trial["evidence_lifecycle"] = (
            "active"
            if directory.parent == RESULTS / "cases"
            else str(directory.parent.parent.relative_to(RESULTS))
        )
        trial["application_cgroup_captures"] = {
            capture.name: load(capture)
            for capture in sorted(directory.glob("cgroup-*.json"))
        }
        for actor in ("a", "b"):
            file = directory / f"done-{actor}.json"
            if file.exists():
                trial[f"writer-{actor}"] = load(file)
            native = directory / f"cgroup-writer-{actor}.json"
            if native.exists():
                trial[f"native-writer-{actor}"] = load(native)
        trial["correctness"] = load(directory / "case-status.json")
        if (directory / "fenced-a.json").exists():
            trial["native_fencing"] = load(directory / "fenced-a.json")
        trial["sampled_resources"] = resources(
            RESULTS / f"resources-{trial['run']}.jsonl"
        )
        trial["backend_deltas"] = backend_deltas(trial["before"], trial["after"])
        trial["backend_allocated_bytes"] = {
            phase: int(trial[phase]["allocated_kib"].split()[0]) * 1024
            for phase in ("before", "after")
        }
        trials.append(trial)
    matrix = benchmark_matrix(trials)
    failed = []
    for run, directory in sorted(cases.items()):
        path = directory / "case-status.json"
        if not path.exists():
            continue
        value = load(path)
        if not value["passed"]:
            failed.append({"run": run, **value})
    report = {
        "slatedb": "0.18.1",
        "depth": 3,
        "backend_contract": load(ROOT / "config/backend-contract.json"),
        "matrix": matrix,
        "trials": trials,
        "failed_cases": failed,
        "backend_restarts": [
            load(path) for path in sorted(RESULTS.glob("backend-restart-*.json"))
        ],
        "cleanup": [load(path) for path in sorted(RESULTS.glob("cleanup-*.json"))],
        "environment": {
            path.stem: load(path) for path in sorted(RESULTS.glob("environment-*.json"))
        },
        "limitations": [
            "One local SeaweedFS backend; no independent-host/object-store HA or power-loss proof.",
            "First six successful trials belong to an interrupted 16-volume-slot run; their rates are not pooled with the corrected 48-slot matrix.",
            "Writer core-seconds/peak memory are native container lifetime counters; backend I/O deltas and sampled CPU/memory have different observation windows.",
            "Historical fixed-name writer/live-reader captures are preserved; full-verifier captures are missing historically and are not reconstructed. Current timestamped captures are independent invocation/container-lifetime snapshots, not additive per-operation costs.",
            "Historical backend snapshots lack container counter-epoch evidence. Their raw counters remain preserved, but CPU/I/O differences are unavailable; increasing values alone cannot rule out a container restart.",
            "I/O differences and rates retain each major:minor device separately. Stacked devices are not summed; missing/empty data or changed CPU/I/O counter field/device sets are unavailable, never defaulted to zero.",
            "New trials compare the embedded source manifests on both workers before source input and timing. Historical missing source identity is not inferred from the current checkout; matrix groups separate source hashes and isolate unknown historical identities by lifecycle. Equal source hashes alone do not prove matched resource budgets or environments.",
            "Object bytes include WAL/manifests/checkpoints/SST/GC backlog. Native LZ4 is enabled, but an isolated codec ratio is unavailable.",
            "First/repeated point reads follow a full scan and do not establish physical cold storage.",
            "Device I/O latency and queue depth are unavailable. Empty cgroup I/O counters are unavailable, not zero.",
            "Initial orchestration used the host kubectl 1.34 against Kubernetes 1.37, outside supported skew. The timed data path used native Rust/S3 throughout; a matching example-local kubectl was subsequently installed for remaining checks.",
            "Environment details were captured during the matrix, not before every trial; actor image/resource specs and kubelet histories remain preserved. This is a bounded local baseline, not stage-4 comparative qualification.",
            "No matched competitor, saturation sweep, long soak or general linearizability proof.",
        ],
    }
    (ROOT / "reports/QUALIFICATION.json").write_text(
        json.dumps(report, indent=2) + "\n"
    )
    print(json.dumps(matrix, indent=2))


if __name__ == "__main__":
    main()
