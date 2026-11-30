"""Inspect copied Kafka magic-2 record sections with the source-bound native tool.

CRC coverage, codec and counter scopes match the original parser. Physical data
includes aborted transactions, not only read_committed records. No broker I/O.
"""

import json
import sys

import retained_history


def inspect(path):
    name = str(path)
    return retained_history.compression([name])[name]


def main():
    if len(sys.argv) < 2:
        raise SystemExit("usage: inspect_compression.py SEGMENT.log ...")
    print(json.dumps(retained_history.compression(sys.argv[1:]), indent=2), flush=True)


if __name__ == "__main__":
    main()
