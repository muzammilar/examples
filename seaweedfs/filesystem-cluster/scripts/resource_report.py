"""Print the native Docker resource summary for a retained filesystem window."""

import argparse
import json
from pathlib import Path

from report import resource_window


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("window", type=Path)
    args = parser.parse_args()
    print(json.dumps(resource_window(args.window), indent=2), flush=True)
