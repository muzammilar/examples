# Native verification used former replica locations

Ozone **2.2.2**, revision `01e1be11f064b770dec1c0452f3e669e1125563f`.
After DataNode loss, repair and return, independent S3 GETs verified every
acknowledged body. SCM reported three healthy CLOSED replicas with matching
sequence, block counts and sizes. The native command below nevertheless exited
**0** while its JSON verdict was **`pass: false`**: **191 of 419 keys failed**.

```sh
make replica-check
```

The underlying `ozone debug replicas verify` command requests checksums, block
existence and container state for all keys and three replicas. There were **195
failed block-replica checks of each type**, all naming containers absent from
former holders of containers **1–5**. This was not evidence that 191 objects were
lost: the logical bodies were independently correct, and current SCM placement
did not include those removed copies. The wrapper reads the JSON verdict and
correctly fails even when the native CLI exits zero.

Tagged [`ReplicasVerify.processKey`](https://github.com/apache/ozone/blob/ozone-2.2.2/hadoop-ozone/cli-debug/src/main/java/org/apache/hadoop/ozone/debug/replicas/ReplicasVerify.java)
calls `getKeyInfo(volume, bucket, key, false)` and traverses its pipeline members.
The fourth argument in
[`RpcClient`](https://github.com/apache/ozone/blob/ozone-2.2.2/hadoop-ozone/client/src/main/java/org/apache/hadoop/ozone/client/rpc/RpcClient.java)
is `forceUpdateContainerCache`, passed to `setForceUpdateContainerCacheFromSCM`.
This supports stale OM placement in the verifier path as the mechanism. We did
not patch the upstream verifier or independently isolate every cache transition.

One retained-state OM restart sequence, followers first then leader, followed by
the same verifier produced **419/419 keys passing**, including all three native
checks on every reported replica. No DataNode restart, object rewrite, source
reload or volume reset occurred in this sequence. Both original and later native
summaries remain in [the qualification report](../../reports/QUALIFICATION.json).

The recovery was **not continuously available under the strict test**: **18 of
19** fresh full-control read probes passed; **one failed after about 10.37 s**
during leader restart. `make rolling-restart` correctly exited nonzero. The next
probe and final complete readback passed. It is a bounded cache-recovery
observation, not a general recommendation to restart all metadata roles whenever
verification fails. Compare current SCM placement, preserve logs and verify
logical bodies before choosing recovery. Keep one metadata majority alive.

Raw native documents, source journals and restart timestamps remain ignored in
`results/`. The failed check remains failed; the later success does not erase it.
