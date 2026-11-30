"""Native migration ordering; optional ACK admission remains separately fenced."""

import argparse
from pathlib import Path
from evidence_check import launch_bootstrap


def main():
    return launch_bootstrap(Path(__file__).resolve().parents[1], "signoz")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--admission-control",
        action="store_true",
        help="New small diagnostic input after auditing retained ACKs; never clears original failures",
    )
    arguments = parser.parse_args()
    main()
    if arguments.admission_control:
        from evidence import cases, audit
        from workload import publish_case

        for case in cases():
            audit(case)
        publish_case("control", 100)
