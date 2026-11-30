"""Observe the native shard IDs present in the journals."""

from shard_observations import summarize, timestamp as timestamp


def observations(case, markers, ended):
    return summarize(case, markers, ended, scope="observed")
