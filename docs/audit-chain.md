# Local audit history

Keep `NANOVM_AUDIT_LOG` for the existing plain JSON Lines file. To opt in
to chained v1 segments, stop the server, archive and independently protect
the complete old log, unset `NANOVM_AUDIT_LOG`, then point
`NANOVM_AUDIT_CHAIN_DIR` at a new empty directory. Use a private local
filesystem with working advisory locks and a trusted stable parent. Make
the directory owner-only (0700), owned by the service account. Do not put
legacy files, checkpoints, sockets or temporary files inside. The service
refuses both modes together and refuses startup if verification fails.

Each line contains version 1, sequence, previous digest, the original event
and a digest. SHA-256 covers compact JSON encoding of the tuple
`["nanovm-audit-v1", sequence, previous_digest, event]`. Sequence starts
at one. Local paths over 4096 bytes are replaced with `[oversized path]`
and flagged with `path_truncated`. Invalid or oversized events are rejected
before writing and do not disable subsequent valid appends. The initial previous digest is 64 zeros. Replay verifies every
canonical line in contiguous numbered files, including terminated newlines,
with a 64 KiB limit per line including its newline and a maximum of
4096 segments. There is no byte or record limit per segment. Monitor
disk use and allow time to replay the complete history at startup. Preserve
original bytes and file modes. The chain starts at migration. Do not
concatenate legacy history or remove a prefix to reclaim space.

## Verification and rotation

Build the offline helper with `cargo build -p control-plane --bin nanovm-audit`.
Stop the writer before either operation. From a source build run

```sh
target/debug/nanovm-audit check "$NANOVM_AUDIT_CHAIN_DIR"
target/debug/nanovm-audit rotate "$NANOVM_AUDIT_CHAIN_DIR"
```

Save the output (`v1 SEQUENCE DIGEST`) independently of the writer.
For a previous nonempty checkpoint, supply its positive sequence and
64-character lowercase digest from trusted storage, even after rotation.

```sh
target/debug/nanovm-audit check "$NANOVM_AUDIT_CHAIN_DIR" \
  --trusted-seq "$SAVED_SEQUENCE" --trusted-digest "$SAVED_DIGEST"
```

This checks the retained prefix at that sequence, verifies any later
records and prints the current tip. It rejects a shorter history or a
different digest at the checkpoint. Losing events written after the
checkpoint can still leave a valid suffix. Retain new tips independently.
These options apply only to `check` and never modify the chain.

Rotation
checks all segments and atomically creates the next empty file under the
same directory lock. It syncs the file and directory. It refuses an empty
active segment. After an interrupted rotation inspect the directory and run
check before restarting. An empty **last** segment can be resumed. Do not
use copytruncate, live renames or multiple writers. A lock conflict fails.

## What failures mean

A successful local append calls `sync_data` before advancing the tip.
This adds synchronous storage latency to audited requests. A write, sync
or active-file identity failure stops further local appends until restart.
Alert on server errors. Request outcomes are independent of logging, so
a mutation can succeed even if the record is missing. A bounded HTTP sink,
when enabled, still receives the original event through its independent
best-effort queue. Saturation can drop remote events. No network collector
is required for local verification.

For a torn line, corruption or a gap, stop the service and preserve the
entire directory for investigation. Compare to separately secured records.
Restore a complete independently verified copy into a new private directory
and verify before starting. If history cannot be restored, retain the
damaged files, document the gap and seek explicit authorization for a new
chain. There is no automatic trimming or salvage.

A local consistency check alone cannot prove completeness, prevent an
operator rewriting and recomputing history or detect loss of an entire
suffix. Protect checkpoints independently. A successful check does not
establish that every request was logged or delivered remotely.
