"""Launch this owned ClickStack bootstrap through the shared native source gate."""

from pathlib import Path
from evidence_check import launch_bootstrap


def bootstrap():
    return launch_bootstrap(Path(__file__).resolve().parents[1], "clickstack")


if __name__ == "__main__":
    bootstrap()
