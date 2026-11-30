"""Observe the original shard-zero journal scope."""

from shard_observations import summarize, timestamp as timestamp


def observations(case, markers, ended):
    return summarize(case, markers, ended, scope="one")
