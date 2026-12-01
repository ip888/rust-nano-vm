package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;
import com.fasterxml.jackson.annotation.JsonProperty;

/** One snapshot from a paginated list response. */
@JsonIgnoreProperties(ignoreUnknown = true)
public record SnapshotSummary(
        long id,
        String display,
        @JsonProperty("vcpu_count") Integer vcpuCount,
        @JsonProperty("memory_bytes") Long memoryBytes,
        @JsonProperty("page_size") Integer pageSize,
        @JsonProperty("kernel_cmdline") String kernelCmdline) {}
