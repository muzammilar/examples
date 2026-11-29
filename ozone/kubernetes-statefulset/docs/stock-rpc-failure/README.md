# Stock RPC configuration: failed OM availability

The first Ozone 2.2.2 Kubernetes lifecycle failed its OM-outage availability gate.
This result remains failed after the tuned gateway succeeds. The actual original
[gateway environment](gateway-env.json) had no RPC timeout overrides; the common
`deploy/ozone.env`, image, resource budgets and Rust client deadline were otherwise
the same. The original controller/deployment source is preserved at
[commit 1e55fe9](https://github.com/muzammilar/examples/tree/1e55fe9/ozone/kubernetes-statefulset).

Case `run-1795964418952448755` removed the actual `om2` leader by scaling its
StatefulSet to zero with retained storage. Another OM became leader, but the
gateway retried the removed Pod's old address. Gateway logs recorded
`maxRetries=45` at roughly 20-second intervals. An independent old-object GET
timed out after 10 seconds while the original OM was still absent.

Of 256 unique PUTs, **251 acknowledged and five timed out ambiguously**. After
restoring the original member, all 251 acknowledged bodies matched exactly;
two ambiguous objects were present and correct, and three were not observed at
verification time. Their absence does not prove they never committed. The
cluster was cleaned up only after exact recovery readback, preserving histories
under ignored `results/retired/`. The failed case and its resource observations
remain in the parent [curated report](../../reports/QUALIFICATION.json).

## Mechanism and bounded workaround

Ozone's outer OM failover policy already avoids ordinary connection retries, but
the relocated Hadoop IPC client's socket-connect timeout follows a separate
retry path. The tagged defaults are 20,000 milliseconds and 45 extra retries on
the same address. A blackholed address can therefore delay failover for about
15 minutes. This matches the saved logs; it does not prove that every failure
in the S3 path has this cause.

The current gateway explicitly sets:

```text
CORE-SITE.XML_ipc.client.connect.timeout=1000
CORE-SITE.XML_ipc.client.connect.max.retries.on.timeouts=0
```

Only the gateway changes. Restart its JVM when changing these settings: the IPC
client caches its connection timeout. The example uses a fresh lifecycle and
checks the settings with native `ozone getconf` after readiness. It retains the
Rust client's 10-second request deadline, disabled mutation retries, original
workload and error budget. A one-second connection timeout is a local-lab choice,
not a universal production recommendation or a bound on total S3 request time.
Slow elections, established RPC stalls, overload and DNS changes remain distinct
failure boundaries. Timeouts still require ambiguous-write reconciliation.

To reproduce the original baseline, use the pinned source commit above in a
separate checkout **after removing any owned `ozone-statefulset` lab**. Run its
five-command lifecycle and `make om-failover` between test and teardown. Do not
reuse another checkout's cluster, kubeconfig or source histories. Reproduction
means preserving a failed result, not weakening its gate or resetting its data.

Sources: [HDDS-17310](https://issues.apache.org/jira/browse/HDDS-17310),
[upstream fix for 2.3.0](https://github.com/apache/ozone/pull/11689),
[tagged OM proxy](https://github.com/apache/ozone/blob/ozone-2.2.2/hadoop-ozone/common/src/main/java/org/apache/hadoop/ozone/om/ha/OMFailoverProxyProviderBase.java),
[tagged relocated IPC client](https://github.com/apache/ozone/blob/ozone-2.2.2/hadoop-hdds/common/src/main/java/org/apache/hadoop/ipc_/Client.java).
