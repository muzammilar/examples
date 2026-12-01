"""Preserve the external witness before stopping or deleting this lab's state."""

import json
import os
import re
from collections import defaultdict
import subprocess
import sys
import time

import lab
from replica_evidence import ReplicaEvidence


def read_object(path):
    if path.is_symlink() or path.resolve() != path:
        raise ValueError("Linked witness metadata")
    value = json.loads(path.read_text())
    if not isinstance(value, dict):
        raise ValueError("Invalid witness metadata")
    return value


def validate_id(value):
    if not isinstance(value, str) or not re.fullmatch("[0-9a-f]{32}", value):
        raise ValueError("Invalid witness fixture or case identity")
    return value


def required_journals(results, fixture, evidence):
    cases = results / "cases"
    if cases.resolve() != cases or (cases.exists() and not cases.is_dir()):
        raise ValueError("Invalid witness case directory")
    by_fixture = defaultdict(list)
    for directory in sorted(cases.iterdir() if cases.is_dir() else ()):
        if directory.is_symlink() or not directory.is_dir():
            raise ValueError("Invalid witness case directory")
        path = directory / "case.json"
        if not path.exists() and not path.is_symlink():
            if any(directory.iterdir()):
                raise ValueError("Nonempty witness case has no identity")
            continue
        case = read_object(path)
        run = validate_id(case["run_id"])
        if run != directory.name:
            raise ValueError("Wrong witness case identity")
        by_fixture[validate_id(case["fixture"])].append(f"./{run}/journal.jsonl")
    if fixture is not None:
        return by_fixture[validate_id(fixture["id"])]
    # A fresh bootstrap may retire the previous fixture index. Its older cases
    # can be ignored only after replaying a completed teardown for those journals.
    if by_fixture:
        for path in sorted(results.glob("teardown-*/completed.json"), reverse=True):
            complete = read_object(path)
            prior = complete.get("fixture")
            if not prior or complete.get("infrastructure_removed") is not True:
                continue
            fixture_id = validate_id(prior["id"])
            if fixture_id not in by_fixture:
                continue
            saved = evidence.check(
                "witness-archive",
                archive=str(path.parent / "witness.tar"),
                required_journals=by_fixture[fixture_id],
            )
            if any(complete.get(field) != value for field, value in saved.items()):
                raise ValueError(
                    "Retired witness archive differs from completed receipt"
                )
            del by_fixture[fixture_id]
            if not by_fixture:
                return []
        raise ValueError("Fixture index missing with unverified case witnesses")
    return []


def sync_directory(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def save_receipt(path, value):
    with path.open("x") as output:
        json.dump(value, output, indent=2)
        output.write("\n")
        output.flush()
        os.fsync(output.fileno())
    sync_directory(path.parent)


def archive(evidence):
    results = lab.ROOT / "results"
    if results.resolve() != results:
        raise ValueError("Linked witness results directory")
    fixture_path = results / "fixture.json"
    fixture = (
        read_object(fixture_path)
        if fixture_path.exists() or fixture_path.is_symlink()
        else None
    )
    journals = required_journals(results, fixture, evidence)
    directory = results / ("teardown-" + str(time.time_ns()))
    directory.mkdir(parents=True)
    target = directory / "witness.tar"
    # Starting this existing helper does not format or mutate HDFS metadata.
    lab.command("start", "tools")
    with target.open("xb") as stream:
        subprocess.run(
            [
                *lab.COMPOSE,
                "exec",
                "-T",
                "--user",
                "hadoop",
                "tools",
                "tar",
                "-C",
                "/witness",
                "-cf",
                "-",
                ".",
            ],
            cwd=lab.ROOT,
            stdout=stream,
            check=True,
            timeout=30,
        )
        stream.flush()
        os.fsync(stream.fileno())
    receipt = dict(
        evidence.check(
            "witness-archive", archive=str(target), required_journals=journals
        ),
        fixture=fixture,
    )
    save_receipt(directory / "receipt.json", receipt)
    sync_directory(results)
    sync_directory(lab.ROOT)
    return directory, receipt


def main():
    mode = sys.argv[1]
    if mode not in ("workload", "infrastructure"):
        raise ValueError(mode)
    evidence = ReplicaEvidence()
    # Freeze mutation before exporting the final witness, including one-off actors.
    ids = lab.command(
        "ps", "--all", "-q", "files-writer", "files-reader"
    ).stdout.split()
    for identifier in ids:
        info = json.loads(
            subprocess.check_output(["docker", "inspect", identifier], text=True)
        )[0]
        labels = info["Config"]["Labels"]
        if labels.get("com.docker.compose.project") != "hadoop-metadata-ha":
            raise ValueError("Unexpected workload ownership")
        if info["State"]["Running"]:
            subprocess.run(
                ["docker", "stop", "--time", "20", identifier], check=True, timeout=30
            )
    directory, receipt = archive(evidence)
    if mode == "workload":
        # Keep quorum services and all volumes for retained-state recovery.
        lab.command(
            "stop",
            "-t",
            "20",
            "zkfc1",
            "zkfc2",
            "nn1",
            "nn2",
            "dn1",
            "dn2",
            "dn3",
            "witness-control",
            "tools",
        )
    else:
        lab.command(
            "--profile", "tools", "down", "--volumes", "--remove-orphans", timeout=180
        )
        if lab.command("ps", "--all", "-q").stdout.strip():
            raise RuntimeError("Owned containers remain")
        receipt["infrastructure_removed"] = True
        save_receipt(directory / "completed.json", receipt)
    print(directory)


if __name__ == "__main__":
    main()
