package app.nanovm.testcontainers;

import app.nanovm.sdk.CreateVmRequest;
import app.nanovm.sdk.ExecRequest;
import app.nanovm.sdk.ExecResult;
import app.nanovm.sdk.ForkResult;
import app.nanovm.sdk.Health;
import app.nanovm.sdk.NanoVmClient;
import app.nanovm.sdk.PortForward;
import app.nanovm.sdk.VmHandle;
import app.nanovm.sdk.VmState;
import app.nanovm.sdk.VmStatus;
import java.io.IOException;
import java.net.URI;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Duration;
import java.util.ArrayList;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Objects;
import java.util.Set;
import java.util.concurrent.CompletableFuture;
import org.testcontainers.images.builder.Transferable;
import org.testcontainers.lifecycle.Startable;
import org.testcontainers.utility.MountableFile;

/**
 * A Testcontainers-compatible {@link Startable} backed by NanoVM snapshot forks.
 *
 * <p>The control plane, not Docker, owns the guest networking. HTTP readiness and requests use the
 * authenticated guest proxy exposed by the Java SDK. The host address and port retained in {@link
 * NanoVmEndpoint} are informational metadata and are not guaranteed to be reachable remotely.
 */
public final class NanoVmContainer implements Startable {
    private final NanoVmClient client;
    private final boolean ownsClient;
    private final CreateVmRequest coldStartRequest;
    private final List<Integer> exposedPorts;
    private final NanoVmWaitStrategy waitStrategy;
    private final List<QueuedFile> filesToCopy;

    private final Object lifecycleMonitor = new Object();
    private VmHandle activeVm;
    private Long snapshotId;
    private boolean ownsSnapshot;
    private boolean started;
    private boolean closed;

    private NanoVmContainer(Builder builder, NanoVmClient client, boolean ownsClient) {
        this.client = client;
        this.ownsClient = ownsClient;
        this.coldStartRequest = builder.coldStartRequest;
        this.exposedPorts = List.copyOf(builder.exposedPorts);
        this.waitStrategy = builder.waitStrategy;
        this.filesToCopy = List.copyOf(builder.filesToCopy);
        this.snapshotId = builder.snapshotId;
        if (snapshotId == null && waitStrategy == null) {
            throw new IllegalArgumentException(
                    "a wait strategy is required when warming a VM without an existing snapshot");
        }
    }

    public static Builder builder() {
        return new Builder();
    }

    @Override
    public void start() {
        synchronized (lifecycleMonitor) {
            ensureOpen();
            if (started && activeVm != null) {
                return;
            }
            retryFailedCleanup();
            Health health = client.health();
            if (!health.ok()) {
                throw new IllegalStateException("NanoVM control plane is unhealthy");
            }
            try {
                Long sourceSnapshot = snapshotId;
                if (sourceSnapshot == null) {
                    sourceSnapshot = warmSnapshot();
                }
                ForkResult fork = client.forkSnapshot(sourceSnapshot);
                activeVm = fork.vm();
                copyQueuedFiles();
                if (waitStrategy != null) {
                    waitStrategy.waitUntilReady(this);
                }
                started = true;
            } catch (RuntimeException failure) {
                // An interrupted readiness probe restores the flag. Let the
                // synchronous SDK wait for cleanup before passing it back.
                boolean interrupted = Thread.interrupted();
                try {
                    cleanupAfterFailedStart(failure);
                } finally {
                    if (interrupted) {
                        Thread.currentThread().interrupt();
                    }
                }
                throw failure;
            }
        }
    }

    @Override
    public void stop() {
        synchronized (lifecycleMonitor) {
            // Retain failed cleanup handles, but never treat them as a
            // successfully started VM on the next call to start().
            started = false;
            RuntimeException failure = null;
            if (activeVm != null) {
                try {
                    client.destroyVm(activeVm.id());
                    activeVm = null;
                } catch (RuntimeException error) {
                    failure = error;
                }
            }
            if (failure == null && ownsSnapshot && snapshotId != null) {
                try {
                    client.deleteSnapshot(snapshotId);
                    ownsSnapshot = false;
                    snapshotId = null;
                } catch (RuntimeException error) {
                    failure = error;
                }
            }
            if (failure != null) {
                throw failure;
            }
        }
    }

    @Override
    public void close() {
        synchronized (lifecycleMonitor) {
            if (closed) {
                return;
            }
            RuntimeException failure = null;
            try {
                stop();
            } catch (RuntimeException error) {
                failure = error;
            }
            if (failure == null) {
                if (ownsClient) {
                    client.close();
                }
                closed = true;
            }
            if (failure != null) {
                throw failure;
            }
        }
    }

    public boolean isRunning() {
        synchronized (lifecycleMonitor) {
            ensureActive();
            VmStatus status = client.getVm(activeVm.id());
            return status.state() == VmState.RUNNING;
        }
    }

    public long getVmId() {
        synchronized (lifecycleMonitor) {
            ensureActive();
            return activeVm.id();
        }
    }

    public String getContainerId() {
        return Long.toString(getVmId());
    }

    public List<Integer> getExposedPorts() {
        return exposedPorts;
    }

    public String getHost() {
        if (exposedPorts.isEmpty()) {
            throw new IllegalStateException("at least one guest port must be exposed");
        }
        return getEndpoint(exposedPorts.get(0)).hostAddress();
    }

    public Integer getMappedPort(int guestPort) {
        return getEndpoint(guestPort).hostPort();
    }

    public NanoVmEndpoint getEndpoint(int guestPort) {
        synchronized (lifecycleMonitor) {
            ensureActive();
            var endpoint =
                    activeVm.endpoints().stream()
                            .filter(value -> value.guestPort() == guestPort)
                            .findFirst()
                            .orElseThrow(
                                    () ->
                                            new IllegalArgumentException(
                                                    "VM "
                                                            + activeVm.id()
                                                            + " does not expose guest port "
                                                            + guestPort));
            return new NanoVmEndpoint(
                    activeVm.id(),
                    guestPort,
                    endpoint.hostAddress(),
                    endpoint.hostPort(),
                    client.baseUri(),
                    client.endpoint(activeVm.id(), guestPort));
        }
    }

    public ExecResult execInContainer(String program, String... args) {
        return execInContainer(ExecRequest.of(program, args));
    }

    public ExecResult execInContainer(ExecRequest request) {
        synchronized (lifecycleMonitor) {
            ensureActive();
            return client.exec(activeVm.id(), request);
        }
    }

    public CompletableFuture<ExecResult> execInContainerAsync(String program, String... args) {
        synchronized (lifecycleMonitor) {
            ensureActive();
            return client.execAsync(activeVm.id(), ExecRequest.of(program, args));
        }
    }

    public void copyFileToContainer(Transferable transferable, String containerPath) {
        Objects.requireNonNull(transferable, "transferable");
        Objects.requireNonNull(containerPath, "containerPath");
        byte[] content;
        if (transferable instanceof MountableFile mountableFile) {
            Path source = Path.of(mountableFile.getResolvedPath());
            if (Files.isDirectory(source)) {
                throw new UnsupportedOperationException(
                        "directory copies are not supported by the control-plane file API");
            }
            try {
                content = Files.readAllBytes(source);
            } catch (IOException error) {
                throw new IllegalArgumentException(
                        "cannot read transferable file " + source, error);
            }
        } else {
            content = transferable.getBytes();
        }
        synchronized (lifecycleMonitor) {
            ensureActive();
            client.writeFile(
                    activeVm.id(), containerPath, content, transferable.getFileMode() & 0777);
        }
    }

    public void copyFileToContainer(Path source, String containerPath) throws IOException {
        byte[] content = Files.readAllBytes(Objects.requireNonNull(source, "source"));
        copyFileToContainer(Transferable.of(content), containerPath);
    }

    public void copyFileFromContainer(String containerPath, Path destination) throws IOException {
        synchronized (lifecycleMonitor) {
            ensureActive();
            Files.write(destination, client.readFile(activeVm.id(), containerPath));
        }
    }

    public byte[] copyFileFromContainer(String containerPath) {
        synchronized (lifecycleMonitor) {
            ensureActive();
            return client.readFile(activeVm.id(), containerPath);
        }
    }

    public String getLogs() {
        throw new UnsupportedOperationException(
                "the NanoVM control plane does not expose VM console logs");
    }

    public Health getControlPlaneHealth() {
        return client.health();
    }

    public Long getSnapshotId() {
        return snapshotId;
    }

    private Long warmSnapshot() {
        CreateVmRequest request = requestWithExposedPorts();
        VmHandle seed = client.createVm(request);
        activeVm = seed;
        client.startVm(seed.id());
        copyQueuedFiles();
        waitStrategy.waitUntilReady(this);
        long generatedSnapshot = client.snapshotVm(seed.id()).id();
        snapshotId = generatedSnapshot;
        ownsSnapshot = true;
        client.destroyVm(seed.id());
        activeVm = null;
        return generatedSnapshot;
    }

    private void cleanupAfterFailedStart(RuntimeException failure) {
        started = false;
        if (activeVm != null) {
            try {
                client.destroyVm(activeVm.id());
                activeVm = null;
            } catch (RuntimeException cleanup) {
                failure.addSuppressed(cleanup);
            }
        }
        if (activeVm == null && ownsSnapshot && snapshotId != null) {
            try {
                client.deleteSnapshot(snapshotId);
                ownsSnapshot = false;
                snapshotId = null;
            } catch (RuntimeException cleanup) {
                failure.addSuppressed(cleanup);
            }
        }
    }

    private void retryFailedCleanup() {
        if (activeVm == null && !ownsSnapshot) {
            return;
        }
        RuntimeException cleanupFailure =
                new IllegalStateException("cannot start before failed resource cleanup completes");
        cleanupAfterFailedStart(cleanupFailure);
        if (activeVm != null || ownsSnapshot) {
            throw cleanupFailure;
        }
    }

    private CreateVmRequest requestWithExposedPorts() {
        List<PortForward> forwards = new ArrayList<>();
        Set<Integer> configuredPorts = new LinkedHashSet<>();
        if (coldStartRequest.portForwards() != null) {
            coldStartRequest
                    .portForwards()
                    .forEach(
                            port -> {
                                forwards.add(port);
                                configuredPorts.add(port.guestPort());
                            });
        }
        for (Integer port : exposedPorts) {
            if (configuredPorts.add(port)) {
                forwards.add(PortForward.loopback(port, 0));
            }
        }
        return new CreateVmRequest(
                coldStartRequest.vcpus(),
                coldStartRequest.memoryMib(),
                coldStartRequest.kernel(),
                coldStartRequest.rootfs(),
                coldStartRequest.cmdline(),
                coldStartRequest.vsockCid(),
                coldStartRequest.snapshotDir(),
                coldStartRequest.netBackend(),
                forwards.isEmpty() ? null : forwards,
                coldStartRequest.template());
    }

    private void copyQueuedFiles() {
        for (QueuedFile file : filesToCopy) {
            copyFileToContainer(file.transferable(), file.containerPath());
        }
    }

    private void ensureActive() {
        if (activeVm == null) {
            throw new IllegalStateException("NanoVM container is not running");
        }
    }

    private void ensureOpen() {
        if (closed) {
            throw new IllegalStateException("NanoVM container is closed");
        }
    }

    private record QueuedFile(Transferable transferable, String containerPath) {}

    public static final class Builder {
        private URI controlPlaneUri;
        private String apiToken;
        private NanoVmClient client;
        private Long snapshotId;
        private CreateVmRequest coldStartRequest = CreateVmRequest.defaults();
        private Duration connectTimeout = Duration.ofSeconds(10);
        private Duration requestTimeout = Duration.ofSeconds(30);
        private final Set<Integer> exposedPorts = new LinkedHashSet<>();
        private NanoVmWaitStrategy waitStrategy;
        private final List<QueuedFile> filesToCopy = new ArrayList<>();

        private Builder() {}

        public Builder controlPlaneUri(URI uri) {
            this.controlPlaneUri = Objects.requireNonNull(uri, "uri");
            return this;
        }

        public Builder controlPlaneUrl(String url) {
            return controlPlaneUri(URI.create(url));
        }

        public Builder apiToken(String token) {
            this.apiToken = token;
            return this;
        }

        public Builder client(NanoVmClient client) {
            this.client = Objects.requireNonNull(client, "client");
            return this;
        }

        public Builder snapshotId(long snapshotId) {
            if (snapshotId < 0) {
                throw new IllegalArgumentException("snapshotId must not be negative");
            }
            this.snapshotId = snapshotId;
            return this;
        }

        public Builder coldStartRequest(CreateVmRequest request) {
            this.coldStartRequest = Objects.requireNonNull(request, "request");
            return this;
        }

        public Builder connectTimeout(Duration timeout) {
            this.connectTimeout = Objects.requireNonNull(timeout, "timeout");
            return this;
        }

        public Builder requestTimeout(Duration timeout) {
            this.requestTimeout = Objects.requireNonNull(timeout, "timeout");
            return this;
        }

        public Builder withExposedPorts(Integer... ports) {
            Objects.requireNonNull(ports, "ports");
            for (Integer port : ports) {
                if (port == null || port < 1 || port > 65535) {
                    throw new IllegalArgumentException("guest ports must be between 1 and 65535");
                }
                exposedPorts.add(port);
            }
            return this;
        }

        public Builder waitingFor(NanoVmWaitStrategy strategy) {
            this.waitStrategy = Objects.requireNonNull(strategy, "strategy");
            return this;
        }

        public Builder withCopyToContainer(Transferable transferable, String containerPath) {
            filesToCopy.add(
                    new QueuedFile(
                            Objects.requireNonNull(transferable, "transferable"),
                            Objects.requireNonNull(containerPath, "containerPath")));
            return this;
        }

        public Builder withCopyFileToContainer(MountableFile file, String containerPath) {
            return withCopyToContainer(file, containerPath);
        }

        public NanoVmContainer build() {
            if (client != null) {
                if (controlPlaneUri != null || apiToken != null) {
                    throw new IllegalStateException(
                            "client cannot be combined with controlPlaneUri or apiToken");
                }
                return new NanoVmContainer(this, client, false);
            }
            if (controlPlaneUri == null) {
                throw new IllegalStateException("controlPlaneUri is required");
            }
            NanoVmClient built =
                    NanoVmClient.builder(controlPlaneUri)
                            .apiToken(apiToken)
                            .connectTimeout(connectTimeout)
                            .requestTimeout(requestTimeout)
                            .build();
            return new NanoVmContainer(this, built, true);
        }
    }
}
