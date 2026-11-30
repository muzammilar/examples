"""Native accounting with Python's original display sums and exact means."""

import statistics

from phase_evidence import check


def parse(text):
    return check("parse", request={"text": text})


def memory_bytes(value):
    return check("memory", request={"value": value})


def summarize(path):
    value = check("summarize", path=path)
    # sum(float) differs across Python versions; retain this small reduction
    # and statistics.mean's exact float-rational rounding on the calling host.
    memory = [round(sum(row)) for row in value.pop("memory_samples")]
    cpu = [sum(row) for row in value.pop("cpu_samples")]
    value.update(
        sampled_aggregate_memory_peak_bytes=max(memory) if memory else None,
        sampled_aggregate_memory_mean_bytes=statistics.mean(memory) if memory else None,
        sampled_cpu_peak_percent_one_core_100=max(cpu) if cpu else None,
        sampled_cpu_mean_percent_one_core_100=statistics.mean(cpu) if cpu else None,
        sample_count=len(memory),
    )
    return value
