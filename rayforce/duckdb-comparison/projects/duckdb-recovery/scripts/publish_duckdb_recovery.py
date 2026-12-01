"""Validate one explicit completed native recovery run and publish compact evidence."""

import argparse
from datetime import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import uuid

import experiment as bench
import write_journal_results as native_evidence
import benchmark_report
from live_journal import reconcile
from journal_restore import fingerprint


def load(path):
    return json.loads(path.read_text())


def read_history(path):
    limit = 128 * 1024 * 1024
    digest = hashlib.sha256()
    rows = []
    with os.fdopen(
        os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb"
    ) as stream:
        before = os.fstat(stream.fileno())
        if not stat.S_ISREG(before.st_mode) or not 0 < before.st_size <= limit:
            raise ValueError(f"Expected a bounded regular history: {path}")
        remaining = before.st_size
        while remaining:
            record = stream.readline(remaining)
            if not record.endswith(b"\n"):
                raise ValueError(f"Incomplete history: {path}")
            digest.update(record)
            rows.append(json.loads(record))
            remaining -= len(record)
        after = os.fstat(stream.fileno())
        if (
            before.st_size != after.st_size
            or before.st_mtime_ns != after.st_mtime_ns
            or before.st_ctime_ns != after.st_ctime_ns
            or not os.path.samestat(after, path.lstat())
        ):
            raise RuntimeError(f"History changed during capture: {path}")
    return rows, digest.hexdigest()


def activity_request(samples, events):
    timing_fields = ("kind", "phase", "invocation_ns", "monotonic_ns", "status")
    return {
        "resources": samples,
        "events": [
            {field: event[field] for field in timing_fields}
            for event in events
            if event["kind"] in ("read", "write")
        ],
    }


def counters(text, elapsed):
    if elapsed <= 0:
        raise ValueError("resource observation window must be positive")
    result = {
        "cpu_core_seconds": int(re.search(r"^usage_usec (\d+)$", text, re.M)[1]) / 1e6,
        "user_core_seconds": int(re.search(r"^user_usec (\d+)$", text, re.M)[1]) / 1e6,
        "system_core_seconds": int(re.search(r"^system_usec (\d+)$", text, re.M)[1])
        / 1e6,
        "process_peak_rss_bytes": int(re.search(r"^VmHWM:\s+(\d+) kB$", text, re.M)[1])
        * 1024,
        "cgroup_peak_bytes": int(text.split("__MEMORY__\n")[1].splitlines()[0]),
        "memory_events": dict(
            line.split()
            for line in text.split("__MEMORY_EVENTS__\n")[1]
            .split("__IO__")[0]
            .strip()
            .splitlines()
        ),
        "io": bench.io_counters(text.split("__IO__\n")[1], elapsed),
        "observed_window_s": elapsed,
    }
    result["cpu_utilization_percent_one_core_100"] = (
        100 * result["cpu_core_seconds"] / elapsed
    )
    return result


def publish(root):
    body_pin = native_evidence.preflight()
    pin = benchmark_report.preflight()
    root = root.absolute()
    if (
        root.resolve(strict=True) != root
        or root.parent != bench.RESULTS / "duckdb-live"
    ):
        raise ValueError("select an owned duckdb-live result directory")
    result, setup, controller = (
        load(root / name) for name in ("result.json", "setup.json", "controller.json")
    )
    if (
        result["passed"] is not True
        or controller["cleanup_errors"]
        or (root / "failure.json").exists()
    ):
        raise RuntimeError("recovery/cleanup did not pass")
    for name, digest in setup["source_sha256"].items():
        if hashlib.sha256((bench.ROOT / name).read_bytes()).hexdigest() != digest:
            raise RuntimeError("tested source differs: " + name)
    for name, digest in setup["fixture"]["sha256"].items():
        with (bench.RESULTS / "data" / name).open("rb") as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != digest:
                raise RuntimeError("fixture differs: " + name)
    events, history_sha = read_history(root / "history.jsonl")
    if reconcile(
        bench.RESULTS / "data/trades.csv",
        root / "state/recovered.csv",
        events,
        expected_pin=body_pin,
    ) != {key: value for key, value in result["proof"].items() if key != "customers"}:
        raise RuntimeError("replayed persisted witness proof differs")
    if (root / "state/customers.csv").read_bytes() != (
        bench.RESULTS / "data/customers.csv"
    ).read_bytes():
        raise RuntimeError("persisted customer bodies differ")
    files = sorted(
        p
        for p in (root / "state").iterdir()
        if p.is_file() and p.name.startswith("events.duckdb")
    )
    if fingerprint(files) != result["native_files"]:
        raise RuntimeError("native exported file hashes differ")
    for cycle in (1, 2):
        killed = load(root / f"cycle-{cycle}-killed.json")
        if killed["State"]["Running"] or killed["State"]["ExitCode"] != 137:
            raise RuntimeError("crash not established")
    stopped = load(root / "server-stopped.json")
    if stopped["State"]["Running"] or stopped["State"]["ExitCode"]:
        raise RuntimeError("final graceful close failed")
    images, identities, native = set(), {}, {}
    for path in sorted(root.glob("*-inspection.json")):
        info = load(path)
        role = info["Config"]["Labels"]["com.docker.compose.service"]
        role = "server" if role == "database" else info["Name"].split("-")[1]
        if role not in {"server", "writer", "reader", "control"}:
            raise RuntimeError("unknown native resource role")
        budget = (4 * 1024**3) if role == "server" else 512 * 1024**2
        if (
            any(
                info["HostConfig"][field] != budget
                for field in ("Memory", "MemorySwap")
            )
            or info["HostConfig"]["NanoCpus"] != 10**9
        ):
            raise RuntimeError("effective resource budget differs")
        images.add(info["Image"])
        generation = info["State"]["StartedAt"]
        identities.setdefault(role, set()).add((info["Id"], generation))
        observation = load(
            path.with_name(path.name.replace("-inspection.json", "-native.json"))
        )
        text = "__PROCESS__\n" + observation["process_status"]
        for key, tag in (
            ("cpu.stat", "CPU"),
            ("memory.peak", "MEMORY"),
            ("memory.events", "MEMORY_EVENTS"),
            ("io.stat", "IO"),
        ):
            text += "\n__" + tag + "__\n" + observation["cgroup"][key]
        native.setdefault(role, {})[path.name] = {
            "generation": generation,
            "counters": counters(
                text,
                observation["observed_unix_ns"] / 1e9
                - datetime.fromisoformat(generation.replace("Z", "+00:00")).timestamp(),
            ),
            "scope": "pre-stop checkpoint, lower bound on generation lifetime",
        }
    if (
        len(images) != 1
        or len(identities.get("server", [])) != 3
        or any(
            len(identities.get(role, [])) != 1
            for role in ("writer", "reader", "control")
        )
    ):
        raise RuntimeError(
            "expected three server generations and unchanged independent sessions"
        )
    for role in ("server", "writer", "reader", "control"):
        path = root / ("server-final.log" if role == "server" else role + ".stderr")
        matches = re.findall(r"^__DUCKDB_FINAL__([0-9a-f]+)$", path.read_text(), re.M)
        if len(matches) != 1:
            raise RuntimeError("missing post-close native resource counters: " + role)
        text = bytes.fromhex(matches[0]).decode()
        elapsed = int(text.split("__ELAPSED_NS__\n")[1].splitlines()[0]) / 1e9
        native[role]["final"] = {
            "counters": counters(text, elapsed),
            "scope": "after native handles close; server only final generation, killed generations remain lower bounds",
        }
    samples, resource_history_sha = read_history(root / "resources.jsonl")
    activity = benchmark_report.invoke(
        ["--duckdb-recovery-activity"],
        pin,
        request=activity_request(samples, events),
    )
    report = {
        "source_directory": str(root.relative_to(bench.ROOT)),
        "setup": setup,
        "result": result,
        "controller": controller,
        "native_storage_evidence": [
            event
            for event in events
            if event["kind"] == "control"
            and (
                "pragma_storage_info" in event["source"]
                or "current_setting" in event["source"]
            )
        ],
        "initialization": load(root / "initialization.json"),
        "image_id": next(iter(images)),
        "native_resources": native,
        **activity,
        "history_sha256": history_sha,
        "resource_history_sha256": resource_history_sha,
        "limits": [
            "one functional trial, no performance ranking",
            "checkpoint/resource-exec overhead included",
            "killed-generation CPU/I/O snapshots are lower bounds; final generation has post-close counters",
            "sample CPU deltas exclude phase/generation transitions; memory is sample mean",
            "network counters cumulative, not per-phase deltas",
            "block I/O is Linux VM/cgroup, not physical host device I/O",
            "device latency/queue depth and host physical writes unavailable",
            "historical-resident reads are not OS-cold",
        ],
        "publisher_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
        "activity_tool_source_sha256": pin[0],
        "activity_tool_binary_sha256": pin[1],
        "publication_body_verifier": native_evidence.body_verifier(body_pin),
    }
    published = benchmark_report.publish_new(
        report, root / f"recovery-publication-{uuid.uuid4().hex}.json"
    )
    print("Published verified DuckDB live recovery evidence:", published)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("result_directory", type=Path)
    publish(parser.parse_args().result_directory)
