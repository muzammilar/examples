"""Native phase/resource admission with Python's exact rational sample means."""

from pathlib import Path
from report_evidence import ReportEvidence, check_inputs, finish_resources


def parse(text):
    return ReportEvidence().check("parse", text=text)


def memory_bytes(value):
    return ReportEvidence().check("memory", text=value)


def summarize(path):
    path = Path(path).absolute()
    root = path.parent.parent
    answer = ReportEvidence(root).check("resources", path)
    value = finish_resources(answer["value"])
    check_inputs(answer["inputs"])
    return value
