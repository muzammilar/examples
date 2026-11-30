"""Shared offline resource-summary command used by this example's publishers."""

import json
from pathlib import Path
import sys
from offline_report import run


def main():
    if len(sys.argv) != 2:
        raise RuntimeError("usage: resource_report.py RESOURCE_WINDOW")
    print(json.dumps(run("resources", Path(sys.argv[1])), indent=2), flush=True)


if __name__ == "__main__":
    main()
