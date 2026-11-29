"""Offline reduction of native witnesses, kubelet samples and backend counters."""

from collections import defaultdict
import json
from pathlib import Path
import statistics

ROOT = Path(__file__).resolve().parents[1]
RESULTS = ROOT / "results"


def load(path):
    return json.loads(path.read_text())


def counters(text):
    result = defaultdict(int)
    for line in text.splitlines():
        parts = line.split()
        if len(parts) == 2 and "=" not in parts[1]:
            result[parts[0]] += int(parts[1])
        else:
            for field in parts[1:]:
                key, value = field.split("=")
                result[key] += int(value)
    return dict(result)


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
    cases = RESULTS / "cases"
    if not cases.exists():
        cases = sorted((RESULTS / "retired").glob("*/cases"))[-1]
    trials = []
    for path in sorted(RESULTS.glob("trial-*.json")):
        trial = load(path)
        directory = cases / trial["run"]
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
        seconds = (trial["after"]["at_ns"] - trial["before"]["at_ns"]) / 1e9
        delta = {}
        for name in ("cpu.stat", "io.stat"):
            before, after = counters(trial["before"][name]), counters(
                trial["after"][name]
            )
            delta[name] = {
                key: after.get(key, 0) - before.get(key, 0)
                for key in before.keys() | after.keys()
            }
            if any(value < 0 for value in delta[name].values()):
                raise ValueError("Backend counters reset within a trial")
        trial["backend_deltas"] = {
            "observed_s": seconds,
            "counters": delta,
            "io_per_s": {
                key: value / seconds for key, value in delta["io.stat"].items()
            },
        }
        trial["backend_allocated_bytes"] = {
            phase: int(trial[phase]["allocated_kib"].split()[0]) * 1024
            for phase in ("before", "after")
        }
        trials.append(trial)
    cells = defaultdict(list)
    for trial in trials:
        if trial["kind"] == "healthy" and "-volume.max=48" in trial.get(
            "backend_args", []
        ):
            rate = (
                trial["writer-a"]["acknowledged_keys"] / trial["writer-a"]["duration_s"]
            )
            cells[(trial["rows"], trial["batch"])].append(rate)
    matrix = [
        {
            "keys": keys,
            "batch": batch,
            "repeats": len(values),
            "keys_per_s": {
                "median": statistics.median(values),
                "min": min(values),
                "max": max(values),
            },
            "scope": "Native writer elapsed time, including durable WAL acknowledgement; each cell's full input independently verified. No physical cold-read or cross-system claim.",
        }
        for (keys, batch), values in sorted(cells.items())
    ]
    failed = []
    for path in sorted(cases.glob("*/case-status.json")):
        value = load(path)
        if not value["passed"]:
            failed.append({"run": path.parent.name, **value})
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
