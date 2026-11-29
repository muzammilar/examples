# Kafka 4 plugin absent from the published Pinot image

Pinot **1.6.0**, image digest
`sha256:922d95a946546b377e9e7a8c208e138bdc91c904d2d6397a89a64a6593c03915`.
The tagged source includes `pinot-kafka-4.0`, but this image's
`/opt/pinot/plugins/pinot-stream-ingestion/` contains only `pinot-kafka-3.0`,
`pinot-kinesis` and `pinot-pulsar`. The retained `table.json` selected
`org.apache.pinot.plugin.stream.kafka40.KafkaConsumerFactory`.

Two fresh table-create attempts returned **HTTP 500**, `{"code":500,"error":null}`.
The controller logged `Could not get StreamMetadata` and an uninformative
`RuntimeException` from `PinotTableIdealStateBuilder.getStreamMetadataList`.
The Kafka topics existed with **three partitions**, one leader/ISR per partition.
Schema creation succeeded; no workload producer started and no data loss was
measured. This is a deployment/configuration failure, not a failed upsert result.
Raw controller logs and the failed fixture receipts remain in ignored `results/`.

The main lab selects the Kafka **3** plugin actually packaged in the image.
A newer broker version does not require matching the plugin's major version;
compatibility must still be exercised. The corrected run's status belongs in the
parent README/report; changing this setting alone does not establish a pass.

[Tagged plugin source](https://github.com/apache/pinot/tree/release-1.6.0/pinot-plugins/pinot-stream-ingestion),
[controller metadata path](https://github.com/apache/pinot/blob/release-1.6.0/pinot-controller/src/main/java/org/apache/pinot/controller/helix/core/PinotTableIdealStateBuilder.java).
