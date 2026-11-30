"""Replay a retained CephFS kernel-client comparison or recovery report."""

import argparse
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
from backup_report import publish
from offline_report import run


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="mode", required=True)
    for mode, extra in (
        ("comparison", ("mounts", "remount")),
        ("recovery", ("namespace",)),
    ):
        command = modes.add_parser(mode)
        paths = ("case", "before", "after", "observer", *extra)
        for name in paths:
            command.add_argument(name, type=Path)
        command.add_argument("--output", type=Path)
        command.set_defaults(paths=paths)
    args = parser.parse_args()
    result = run(
        f"kernel-{args.mode}", *(getattr(args, name).absolute() for name in args.paths)
    )
    target = (
        args.output or ROOT / "results/reports" / f"{args.case.name}-{args.mode}.json"
    ).absolute()
    if args.output is None or args.mode == "comparison":
        if any(path.is_symlink() for path in target.parents):
            raise RuntimeError("Refuse linked report output ancestry")
        target.parent.mkdir(exist_ok=True)
    publish(target, result)
    print(target)


if __name__ == "__main__":
    main()
