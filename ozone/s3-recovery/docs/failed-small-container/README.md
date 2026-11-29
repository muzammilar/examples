# Failed small-container configuration

The first S3 PUT on native Ozone **2.2.2** returned **HTTP 500 / InternalError**.
The gateway logged `OMException: Unsupported block size: 268435456` during
`openKey`. This lab configured **128 MiB containers**, below the native default
**256 MiB block allocation**. This is a lab configuration error, not evidence of
a data-loss bug. The original settings are retained here; the corrected path
uses the tagged upstream HA example's **1 GiB** container size.

One **262,144-byte** object was attempted; **zero writes were acknowledged**.
The client recorded an ambiguous outcome rather than assuming that HTTP 500
proved absence of effects. Subsequent native namespace reconciliation found zero
published keys for this attempt. Histories and gateway errors remain preserved
under the example's ignored results paths. The corrective rollout retained
SCM/OM/DataNode volumes, without formatting or reloading source data. After later
corrected workload/fault tests and full readback, verified final teardown removed
the owned volumes; it did not remove the failed evidence.
