# Direct-memory starvation and a committed timed-out PUT

Native Ozone **2.2.2**, four DataNodes, 384 MiB heaps and an initially imposed
**128 MiB direct-memory limit**. The retained Compose configuration is a failed
configuration snapshot, not an independently runnable project.

A DataNode could not add a Ratis group:

```
OutOfMemoryError: Cannot reserve 33554440 bytes of direct buffer memory
(allocated: 102279733, limit: 134217728)
```

The allocation came from `SegmentedRaftLogWorker`. Other nodes logged group
mismatch/connection failures during retained-state restart. Being 'running' and
reported HEALTHY did not prove every pipeline was usable. This was inadequate
lab sizing, not a demonstrated Ozone corruption bug.

A **262,144-byte** PUT timed out at **10.002 seconds** and received **no ACK**.
Native metadata later showed it published about **31.374 seconds** after opening.
An independent S3 client inside the same isolated Docker network read all bytes:

```
909af4106b6b9f1ae6d22a78fafbcf9b30d8fb89da41e2b69bdee6dca0ea53c3
```

That matches the immutable pre-request witness. The timeout was ambiguous, not
proof of an absent mutation. No retry or source reload was used. The 10-second
client deadline remains unchanged; the corrected path increases DataNode direct
memory to 384 MiB with a 1.5 GiB container budget. Correction requires a rolling
restart preserving volumes and a fresh hash check of this published object.
Raw histories, native logs and independent read remain ignored under `results/`.
The corrected rolling recovery subsequently ran with identical volume identities;
the original ambiguous object was read back after each node returned. Healthy
multipart, OM loss and DataNode loss cases then passed their body oracles. This
does not change the original failed attempt into a successful workload run.
