"""Publish the native project evidence without replacing its historical report."""

from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT.parents[1] / "scripts"))
from project_report import report

LIMITATIONS = [
    "Short serial query trials are diagnostic, not sustained or cluster capacity benchmarks.",
    "Three trials, 30 measured warm queries per family; small-sample p99 is close to the maximum.",
    "New connection does not clear server or OS caches; physical disk-cold is unrun.",
    "Total database caps match; single-query execution/parallelism and preprocessing architectures differ.",
    "All processing/serving costs must be attributed separately; serving latency alone cannot rank complete pipelines.",
    "Docker samples omit some first/last tails, short actors and host/build costs. Native counters may overlap.",
    "One VM and simulated replica roles do not establish independent-host or physical power-loss durability.",
]


def main():
    print(report(ROOT, LIMITATIONS))


if __name__ == "__main__":
    main()
