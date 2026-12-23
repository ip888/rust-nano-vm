package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;
import com.fasterxml.jackson.annotation.JsonProperty;

/** One VM from a paginated list response. */
@JsonIgnoreProperties(ignoreUnknown = true)
public record VmSummary(
        long id,
        String display,
        VmState state,
        Integer vcpus,
        @JsonProperty("memory_mib") Long memoryMib,
        @JsonProperty("kernel_cmdline") String kernelCmdline,
        @JsonProperty("snapshot_dir") String snapshotDir) {
    public VmSummary {
        state = state == null ? VmState.UNKNOWN : state;
    }
}
