package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonInclude;
import com.fasterxml.jackson.annotation.JsonProperty;
import java.util.List;
import java.util.Objects;

/** Parameters for creating a VM. Null fields use control-plane defaults. */
@JsonInclude(JsonInclude.Include.NON_NULL)
public record CreateVmRequest(
        Integer vcpus,
        @JsonProperty("memory_mib") Long memoryMib,
        String kernel,
        String rootfs,
        String cmdline,
        @JsonProperty("vsock_cid") Integer vsockCid,
        @JsonProperty("snapshot_dir") String snapshotDir,
        @JsonProperty("net_backend") NetBackend netBackend,
        @JsonProperty("port_forwards") List<PortForward> portForwards,
        String template) {
    /** Retain the original constructor for callers that do not use the template registry. */
    public CreateVmRequest(
            Integer vcpus,
            Long memoryMib,
            String kernel,
            String rootfs,
            String cmdline,
            Integer vsockCid,
            String snapshotDir,
            NetBackend netBackend,
            List<PortForward> portForwards) {
        this(
                vcpus,
                memoryMib,
                kernel,
                rootfs,
                cmdline,
                vsockCid,
                snapshotDir,
                netBackend,
                portForwards,
                null);
    }

    public CreateVmRequest {
        if (template != null && template.isBlank()) {
            throw new IllegalArgumentException("template must not be blank");
        }
        if (portForwards != null) {
            portForwards = List.copyOf(portForwards);
        }
    }

    public static Builder builder() {
        return new Builder();
    }

    public static CreateVmRequest defaults() {
        return builder().build();
    }

    public static final class Builder {
        private Integer vcpus;
        private Long memoryMib;
        private String kernel;
        private String template;
        private String rootfs;
        private String cmdline;
        private Integer vsockCid;
        private String snapshotDir;
        private NetBackend netBackend;
        private List<PortForward> portForwards;

        public Builder vcpus(int vcpus) {
            this.vcpus = vcpus;
            return this;
        }

        public Builder memoryMib(long memoryMib) {
            this.memoryMib = memoryMib;
            return this;
        }

        /** Select a visible template from the control plane's registry. */
        public Builder template(String name) {
            this.template = Objects.requireNonNull(name, "template");
            return this;
        }

        public Builder kernel(String kernel) {
            this.kernel = Objects.requireNonNull(kernel, "kernel");
            return this;
        }

        public Builder rootfs(String rootfs) {
            this.rootfs = Objects.requireNonNull(rootfs, "rootfs");
            return this;
        }

        public Builder cmdline(String cmdline) {
            this.cmdline = Objects.requireNonNull(cmdline, "cmdline");
            return this;
        }

        public Builder vsockCid(int vsockCid) {
            this.vsockCid = vsockCid;
            return this;
        }

        public Builder snapshotDir(String snapshotDir) {
            this.snapshotDir = Objects.requireNonNull(snapshotDir, "snapshotDir");
            return this;
        }

        public Builder netBackend(NetBackend netBackend) {
            this.netBackend = Objects.requireNonNull(netBackend, "netBackend");
            return this;
        }

        public Builder portForwards(List<PortForward> portForwards) {
            this.portForwards = List.copyOf(portForwards);
            return this;
        }

        public CreateVmRequest build() {
            return new CreateVmRequest(
                    vcpus,
                    memoryMib,
                    kernel,
                    rootfs,
                    cmdline,
                    vsockCid,
                    snapshotDir,
                    netBackend,
                    portForwards,
                    template);
        }
    }
}
