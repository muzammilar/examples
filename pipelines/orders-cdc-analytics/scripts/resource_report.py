"""Keep the historical Orders report shape around the shared native reducer."""

import json
from pathlib import Path
import sys

from resource_evidence import reduce as native_reduce


def reduce(path):
    report = json.loads(native_reduce(path))
    if (
        not isinstance(report, dict)
        or set(report)
        != {
            "evidence",
            "environment",
            "sampled_aggregate_memory_peak_bytes",
            "sampled_aggregate_memory_mean_bytes",
            "actors",
            "limits",
        }
        or not isinstance(report["actors"], list)
    ):
        raise ValueError("Unexpected native resource report shape")
    # These two metrics were absent from this example's original publisher.
    # Keep the historical window scope; do not backfill extra measurements.
    del report["sampled_aggregate_memory_mean_bytes"]
    for actor in report["actors"]:
        del actor["container_lifetime_counters_at_last_sample"]
    return report


def main():
    if len(sys.argv) != 2:
        raise SystemExit("usage: resource_report.py RESOURCE.jsonl")
    print(json.dumps(reduce(Path(sys.argv[1])), indent=2))


if __name__ == "__main__":
    main()
