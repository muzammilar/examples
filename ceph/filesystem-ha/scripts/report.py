"""Publish one native fault diagnostic without replacing historical output."""

import argparse
from pathlib import Path
import lab
from backup_report import publish
from offline_report import run


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("case", type=Path)
    parser.add_argument("resource", type=Path)
    parser.add_argument("native", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    result = run("fault", args.case, args.resource, args.native)
    name = (
        "FAILOVER-" + args.case.name.removeprefix("mds-failover-")
        if args.case.name.startswith("mds-failover-")
        else "STORAGE-" + args.case.name
    )
    target = args.output or lab.ROOT / "reports" / (name + ".json")
    publish(target, result)
    print(target)


if __name__ == "__main__":
    main()
