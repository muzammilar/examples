"""Observe the three declared customer shards."""

from shard_observations import summarize, timestamp as timestamp


def observations(case, markers, ended):
    return summarize(case, markers, ended, scope="three")
