"""Publish source-bound phase evidence without overwriting the historical report."""

import datetime
import fcntl
import math
import os
import statistics
import stat

import lab
from report_evidence import ReportEvidence, check_inputs, finish_resources, publish


def timing(values):
    if not values:
        return None
    samples = sorted(values)
    return dict(
        count=len(samples),
        mean_ms=statistics.mean(samples),
        p50_ms=statistics.median(samples),
        p99_ms=samples[max(0, math.ceil(0.99 * len(samples)) - 1)],
        max_ms=max(samples),
        p999_ms=None,
        note="Nearest-rank p99; fewer than 100 samples makes p99 effectively maximum; no established p99.9",
    )


def main():
    checker = ReportEvidence(lab.ROOT)
    answer = checker.check("report")
    report = answer["value"]
    for row in report["phases"]:
        row["producer_1000_record_batch_with_witness_timing"] = timing(
            row.pop("_producer_samples")
        )
        row["pinned_old_parquet_body_read_timing"] = timing(row.pop("_read_samples"))
        if "_memory_samples" in row["resources"]:
            finish_resources(row["resources"])
        if "fault" in row:
            fault = row["fault"]
            end = datetime.datetime.fromisoformat(
                fault["killed_at"].replace("Z", "+00:00")
            )
            start = datetime.datetime.fromisoformat(
                fault["restarted_at"].replace("Z", "+00:00")
            )
            fault["process_down_s"] = (start - end).total_seconds()
    check_inputs(answer["inputs"])
    report["native_reporter"] = checker.provenance()
    destination = publish(lab.ROOT, report, answer["inputs"], checker)
    print(destination)


if __name__ == "__main__":
    results = lab.ROOT / "results"
    if results.resolve() != results:
        raise RuntimeError("Report evidence requires physical results ancestry")
    lock_path = results / "controller.lock"
    fd = os.open(
        lock_path, os.O_WRONLY | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600
    )
    if not stat.S_ISREG(os.fstat(fd).st_mode):
        os.close(fd)
        raise RuntimeError("Expected regular controller lock")
    with os.fdopen(fd, "a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        main()
