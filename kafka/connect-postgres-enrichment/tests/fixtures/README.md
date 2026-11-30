`compression-batches.json` contains hex-encoded batches and their expected
reports or failures. To reproduce an expectation, decode the fixture to a
temporary file and run the original inspector from commit `20bee9f` with
google-crc32c 1.9.0 and lz4 4.4.5. The payload text exercises framing and
decompression. The independent replay of copied broker segments stays under
ignored `.build/compression-baseline/`.
