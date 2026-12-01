"""Publish the native project evidence without replacing its historical report."""

from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT.parents[1] / "scripts"))
from project_report import report

LIMITATIONS = [
    "Single Docker VM; no independent-host or power-loss proof.",
    "Spark local[1] is a bounded historical recomputation, not Spark cluster capacity.",
    "Separate sink transactions; no atomic publication across both tables.",
    "CSV reference compression is not native database compression; native ZSTD ratio is unavailable.",
    "Docker observations omit some startup/exit tails, short actors and host/build costs; do not sum overlapping counters.",
    "Observer records initial container StartedAt only; restart attribution uses native fault evidence and counter-reset detection, not complete per-epoch sampling.",
    "Physical disk service latency/cold-cache behavior and hard-delete/backfill races remain unrun.",
]


def main():
    print(report(ROOT, LIMITATIONS))


if __name__ == "__main__":
    main()
