package app.nanovm.sdk;

/** Snapshot-scoped facade that deletes the snapshot on resource disposal. */
public final class SnapshotResource implements AutoCloseable {
    private final NanoVmClient client;
    private final long snapshotId;

    SnapshotResource(NanoVmClient client, long snapshotId) {
        this.client = client;
        this.snapshotId = snapshotId;
    }

    public long id() {
        return snapshotId;
    }

    public VmHandle restore() {
        return client.restoreSnapshot(snapshotId);
    }

    public ForkResult fork() {
        return client.forkSnapshot(snapshotId);
    }

    @Override
    public void close() {
        client.deleteSnapshot(snapshotId);
    }
}
