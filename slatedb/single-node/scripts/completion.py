"""Completion gate, separate from durability of a potentially partial ACK set."""


def require_complete_writer(fixture, done):
    if fixture["rows"] != 100 or fixture["payload_bytes"] != 1024:
        raise RuntimeError("Corpus differs from the declared minimal example")
    if done["acknowledged_keys"] != fixture["rows"]:
        raise RuntimeError(
            "Writer did not complete the declared corpus; preserve partial ACKs"
        )
