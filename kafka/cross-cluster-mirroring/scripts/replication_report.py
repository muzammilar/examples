"""MirrorMaker and Connect order reports use each example's C++ build."""

from order_history import Histogram, events, require_reporter, run_report, source_hashes

__all__ = ("Histogram", "events", "reconcile", "require_reporter", "source_hashes")


def reconcile(root, plan, phases, *, expected_sha=None):
    return run_report(root, plan, phases, mode="replication", expected_sha=expected_sha)
