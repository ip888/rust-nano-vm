package app.nanovm.sdk;

import java.util.concurrent.CompletableFuture;

/** VM-scoped facade that destroys the VM when used in try-with-resources. */
public final class VmResource implements AutoCloseable {
    private final NanoVmClient client;
    private final long vmId;

    VmResource(NanoVmClient client, long vmId) {
        this.client = client;
        this.vmId = vmId;
    }

    public long id() {
        return vmId;
    }

    public VmStatus status() {
        return client.getVm(vmId);
    }

    public void start() {
        client.startVm(vmId);
    }

    public void stop() {
        client.stopVm(vmId);
    }

    public Snapshot snapshot() {
        return client.snapshotVm(vmId);
    }

    public Snapshot snapshot(String toDirectory) {
        return client.snapshotVm(vmId, toDirectory);
    }

    public ExecResult exec(ExecRequest request) {
        return client.exec(vmId, request);
    }

    public CompletableFuture<ExecResult> execAsync(ExecRequest request) {
        return client.execAsync(vmId, request);
    }

    public NanoVmClient.Endpoint endpoint(int guestPort) {
        return client.endpoint(vmId, guestPort);
    }

    @Override
    public void close() {
        client.destroyVm(vmId);
    }
}
