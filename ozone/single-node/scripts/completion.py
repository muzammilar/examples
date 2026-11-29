"""Completion gate, separate from exact readback of a partial ACK inventory."""


def require_complete_writer(fixture, done):
    if fixture["objects"] != 10 or fixture["payload_bytes"] != 1024:
        raise RuntimeError("Corpus differs from the declared minimal example")
    if (
        done["attempted"] != fixture["objects"]
        or done["acknowledged"] != fixture["objects"]
        or done["ambiguous"] != 0
    ):
        raise RuntimeError(
            "Writer did not complete the declared corpus; preserve partial/ambiguous effects"
        )
