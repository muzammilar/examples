"""Reduce preserved source witnesses and native counters without trusting status flags."""

from collections import defaultdict
from datetime import datetime
import json
from pathlib import Path
import statistics
import zlib

ROOT = Path(__file__).resolve().parents[1]
RESULTS = ROOT / "results"


def load(path):
    return json.loads(path.read_text())


def counters(text):
    values = defaultdict(int)
    for line in text.splitlines():
        fields = line.split()
        if len(fields) == 2 and "=" not in fields[1]:
            values[fields[0]] += int(fields[1])
        else:
            for field in fields[1:]:
                key, value = field.split("=")
                values[fields[0] + "/" + key] += int(value)
    return dict(values)


def sampled(path):
    actors = {}
    networks = {}
    errors = 0
    for line in path.open():
        row = json.loads(line)
        errors += "error" in row
        for pod in row.get("pods", []):
            ref = pod["podRef"]
            if pod.get("network", {}).get("time"):
                network = pod["network"]
                observed = networks.setdefault(
                    ref["uid"],
                    {
                        "name": ref["name"],
                        "first": network,
                        "last": network,
                        "samples": 0,
                        "reset": False,
                    },
                )
                for metric in ("rxBytes", "txBytes"):
                    if (
                        metric in network
                        and metric in observed["last"]
                        and network[metric] < observed["last"][metric]
                    ):
                        observed["reset"] = True
                observed["last"] = network
                observed["samples"] += 1
            for container in pod["containers"]:
                key = (ref["uid"], container["name"])
                actor = actors.setdefault(
                    key,
                    {
                        "name": ref["name"],
                        "container": container["name"],
                        "cpu_pct_one_core": [],
                        "memory_bytes": [],
                        "working_set_bytes": [],
                    },
                )
                for metric, group, field, divisor in [
                    ("cpu_pct_one_core", "cpu", "usageNanoCores", 1e7),
                    ("memory_bytes", "memory", "usageBytes", 1),
                    ("working_set_bytes", "memory", "workingSetBytes", 1),
                ]:
                    if field in container.get(group, {}):
                        actor[metric].append(container[group][field] / divisor)
    network_summary = []
    for observation in networks.values():
        first, last = observation["first"], observation["last"]
        seconds = (
            datetime.fromisoformat(last["time"].replace("Z", "+00:00"))
            - datetime.fromisoformat(first["time"].replace("Z", "+00:00"))
        ).total_seconds()
        summary = {
            "name": observation["name"],
            "samples": observation["samples"],
            "observed_s": seconds,
            "interface": last.get("name"),
        }
        if (
            observation["reset"]
            or seconds <= 0
            or any(
                metric not in first or metric not in last
                for metric in ("rxBytes", "txBytes")
            )
        ):
            summary["unavailable"] = (
                "Counter reset, incomplete fields or no advancing native observation window"
            )
        else:
            summary["byte_deltas"] = {
                metric: last[metric] - first[metric]
                for metric in ("rxBytes", "txBytes")
            }
            summary["bytes_per_s"] = {
                metric: value / seconds
                for metric, value in summary["byte_deltas"].items()
            }
        network_summary.append(summary)
    return {
        "errors": errors,
        "network": network_summary,
        "scope": "Native kubelet interval samples; network deltas use each Pod's native sample window. Short-lived actors may be missed; no synchronized aggregate peak is inferred.",
        "actors": [
            {
                "name": actor["name"],
                "container": actor["container"],
                **{
                    metric: {
                        "samples": len(values),
                        "min": min(values),
                        "max": max(values),
                        "mean": statistics.mean(values),
                    }
                    for metric, values in actor.items()
                    if isinstance(values, list) and values
                },
            }
            for actor in actors.values()
        ],
    }


def main():
    directories = [RESULTS / "cases", *sorted((RESULTS / "retired").glob("*/cases"))]
    cases = {}
    resolved = set()
    for root in directories:
        for path in root.glob("*"):
            if not (path / "fixture.json").exists():
                continue
            if path.name in cases or path.resolve() in resolved:
                raise ValueError("Duplicate source case identity/path")
            cases[path.name] = path
            resolved.add(path.resolve())
    controls = {
        path.read_text().strip()
        for path in [RESULTS / "control-case", *RESULTS.glob("retired/*/control-case")]
        if path.exists()
    }
    trials = []
    cells = defaultdict(list)
    for path in sorted(RESULTS.glob("trial-*.json")):
        trial = load(path)
        directory = cases[trial["run"]]
        fixture = load(directory / "fixture.json")
        status = load(directory / "case-status.json")
        producer = load(directory / "producer-done.json")
        if (
            producer["batch_entities"] != trial["batch_entities"]
            or producer["inter_batch_pause_ms"] != 0
        ):
            raise ValueError(
                "Native producer knobs differ from recorded trial settings"
            )
        acknowledged = 0
        encoded_bytes = 0
        compressed_bytes = 0
        compressor = zlib.compressobj(level=6, wbits=31)
        with (directory / "producer.jsonl").open() as journal:
            for line in journal:
                record = json.loads(line)
                if record["outcome"] != "ack":
                    continue
                for event in record["events"]:
                    body = json.dumps(event, separators=(",", ":")).encode() + b"\n"
                    encoded_bytes += len(body)
                    compressed_bytes += len(compressor.compress(body))
                    acknowledged += 1
        compressed_bytes += len(compressor.flush())
        verifications = [load(p) for p in sorted(directory.glob("verify-*.json"))]
        if (
            not status["passed"]
            or acknowledged != fixture["rows"] * 4
            or producer["acknowledged_events"] != acknowledged
            or not verifications
            or any(
                not v.get("passed")
                or v.get("entities") != fixture["rows"]
                or v.get("stored") != fixture["rows"]
                or v.get("missing")
                or v.get("mismatch")
                for v in verifications
            )
        ):
            raise ValueError(
                f"Incomplete or failed native evidence for {directory.name}"
            )
        trial["producer"] = producer
        trial["verifications"] = verifications
        trial["source_compressibility"] = {
            "event_jsonl_bytes": encoded_bytes,
            "gzip6_bytes": compressed_bytes,
            "scope": "Actual ACK event JSONL, reference compressibility only; not native Pinot segment compression",
        }
        trial["sampled_resources"] = sampled(
            RESULTS / f"resources-{trial['run']}.jsonl"
        )
        seconds = (trial["after"]["at_ns"] - trial["before"]["at_ns"]) / 1e9
        delta = {}
        for actor, after in trial["after"]["actors"].items():
            before = trial["before"]["actors"].get(actor)
            if (
                before is None
                or not before.get("container_epoch")
                or before["container_epoch"] != after.get("container_epoch")
            ):
                delta[actor] = {
                    "unavailable": "Container epoch changed or was not captured; counters cannot be differenced"
                }
                continue
            delta[actor] = {}
            for metric in ["cpu.stat", "io.stat"]:
                a, b = counters(before[metric]), counters(after[metric])
                values = {
                    key: b.get(key, 0) - a.get(key, 0) for key in a.keys() | b.keys()
                }
                if any(value < 0 for value in values.values()):
                    raise ValueError("Counters reset inside observation")
                delta[actor][metric] = values or {
                    "unavailable": "No device counters exposed"
                }
            delta[actor]["observed_s"] = seconds
            delta[actor]["container_epoch"] = after["container_epoch"]
            if seconds <= 0:
                raise ValueError("Non-positive resource observation window")
            if "usage_usec" in delta[actor]["cpu.stat"]:
                delta[actor]["cpu_core_s"] = (
                    delta[actor]["cpu.stat"]["usage_usec"] / 1e6
                )
                delta[actor]["mean_cpu_pct_one_core"] = (
                    delta[actor]["cpu_core_s"] / seconds * 100
                )
            if "unavailable" not in delta[actor]["io.stat"]:
                delta[actor]["io_per_s_by_device"] = {
                    key: value / seconds
                    for key, value in delta[actor]["io.stat"].items()
                }
        trial["actor_counter_deltas"] = delta
        trial["effective_resources"] = {
            name: values["resources"]
            for name, values in trial["after"]["actors"].items()
        }
        trial["allocated_storage_bytes"] = {
            name: {
                phase: {
                    line.split(maxsplit=1)[1]: int(line.split(maxsplit=1)[0]) * 1024
                    for line in trial[phase]["actors"]
                    .get(name, {})
                    .get("allocated_kib", "")
                    .splitlines()
                }
                for phase in ("before", "after")
            }
            for name in trial["after"]["actors"]
        }
        trial["resource_window"] = {
            "start_ns": trial["before"]["at_ns"],
            "end_ns": trial["after"]["at_ns"],
        }
        # Full snapshots remain in ignored trial files; keep derived results
        # and their verified counter identities instead of duplicating raw data.
        del trial["before"], trial["after"]
        trial["application_cgroups"] = {
            p.stem: load(p) for p in sorted(directory.glob("cgroup-*.json"))
        }
        queries = sorted(directory.glob("filtered-queries-*.json"))
        if queries:
            trial["filtered_queries"] = load(queries[-1])
        reader = directory / "live-reader.jsonl"
        observations = (
            [json.loads(line) for line in reader.open()] if reader.exists() else []
        )
        trial["live_reader"] = {
            "queries": len(observations),
            "fail": sum(r["result"] == "fail" for r in observations),
            "max_lagging_entities": max(
                (r.get("lagging_entities", 0) for r in observations), default=0
            ),
        }
        if trial["kind"] == "healthy" and trial["run"] not in controls:
            cells[(trial["rows"], trial["batch_entities"])].append(
                acknowledged / producer["duration_s_including_gate"]
            )
        trials.append(trial)
    failed = [
        {"run": name, **load(path / "case-status.json")}
        for name, path in cases.items()
        if (path / "case-status.json").exists()
        and not load(path / "case-status.json")["passed"]
    ]
    report = {
        "pinot": "1.6.0",
        "depth": 3,
        "backend_contract": load(ROOT / "config/backend-contract.json"),
        "image_pins": load(ROOT / "config/images.json"),
        "workload_build": load(RESULTS / "workload-image.json"),
        "environment": {},
        "trials": trials,
        "failed_cases": failed,
        "incomplete_cases": [
            name
            for name, path in cases.items()
            if not (path / "case-status.json").exists()
        ],
        "matrix": [
            {
                "entities": rows,
                "batch_entities": batch,
                "repeats": len(values),
                "kafka_ack_events_per_s": {
                    "median": statistics.median(values),
                    "min": min(values),
                    "max": max(values),
                },
            }
            for (rows, batch), values in sorted(cells.items())
        ],
        "cleanup": [load(p) for p in sorted(RESULTS.glob("cleanup-*.json"))],
        "limitations": [
            "Kafka ACK rates are not synchronous Pinot visibility or sustained maximum capacity.",
            "Resource deltas include catch-up, verification and query diagnostics; their windows differ from source ACK timing.",
            "Retained tables and logs share native data directories; allocated bytes are whole-role storage, not a per-table codec ratio.",
            "Native assigned replica count does not prove independent exact body readback from every replica.",
            "Query first/repeat passes follow correctness queries and do not establish physical cold storage.",
            "No matched competitor, metadata/Kafka HA, independent backup, physical failure domains or power-loss qualification.",
        ],
    }
    for path in sorted(RESULTS.glob("environment-*.json")):
        header = load(path)
        report["environment"][path.stem] = {
            key: value for key, value in header.items() if key != "nodes"
        }
        report["environment"][path.stem]["nodes"] = [
            {
                "name": node["metadata"]["name"],
                "runtime": node["status"]["nodeInfo"],
                "capacity": node["status"]["capacity"],
                "allocatable": node["status"]["allocatable"],
            }
            for node in header["nodes"]["items"]
        ]
    (ROOT / "reports/QUALIFICATION.json").write_text(
        json.dumps(report, indent=2) + "\n"
    )


if __name__ == "__main__":
    main()
