"""Publish a report only after the native checker qualifies the retained evidence."""

import argparse
import json

import control
import native_evidence


def main(*, publish=True):
    corpus = control.ROOT / "results/corpus/prepared/products.jsonl"
    checked = native_evidence.check("report", control.BASE, control.MODE, corpus)
    if publish:
        control.save(control.BASE / "history.json", checked["history"])
        control.save(control.BASE / "report.json", checked["report"])
    print(json.dumps(checked["report"], indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--stdout-only", action="store_true")
    if parser.parse_args().stdout_only:
        main(publish=False)
    else:
        with control.controller_lock():
            main()
