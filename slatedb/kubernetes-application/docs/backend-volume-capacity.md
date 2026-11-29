# Local backend volume-slot exhaustion

SeaweedFS **4.55**, one backend Pod/PVC. The initial configuration limited the
volume server to **16 slots** with **32 MiB** native volume sizing. Six benchmark
trials completed. The next SlateDB open failed before publishing `opened-a.json`:

```text
No writable volumes and no free volumes left
failed to find writable volumes for collection:slatedb-lab
```

S3 returned **HTTP 500** while creating the database manifest. The writer's
source journal was **zero bytes**: **zero invoked user-data operations and zero
ACKs**, rather than acknowledged data loss. Native Pod state, source witness,
backend logs and the failed verdict remain preserved. About **305,720 KiB** was
allocated under `/data`; this was native volume-slot exhaustion, not exhaustion
of the Docker VM filesystem. Deleted/tombstoned data and allocation policy mean
physical allocated bytes are not a direct measure of writable slot availability.

Recovery increased `-volume.max=16` to **48** and rolled the backend Pod using
the **same PVC**. No prefix, source data or volume was reset. All **214,000**
previously acknowledged database keys read back exactly before new measurement.
The failed pre-input case remains failed and cannot count as a passing trial.
The guarded `reconcile-pre-input RUN=<id>` action permits this classification only
for a failed Pod with an empty journal and no successful database-open marker;
it rejects any invoked/acknowledged user-data history.

The complete nine-trial matrix was then rerun at the fixed larger slot budget.
Those rates are reported separately from the first six trials. Production
operation needs capacity monitoring, reclamation/compaction planning and a
replicated backend; increasing this one lab limit is not backend HA or a general
data-recovery procedure. An interrupted vacuum/GC experiment remains unrun.
