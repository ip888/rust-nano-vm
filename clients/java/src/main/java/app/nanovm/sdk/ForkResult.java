package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;
import com.fasterxml.jackson.annotation.JsonProperty;

/** A forked VM and the server-measured fork metrics. */
@JsonIgnoreProperties(ignoreUnknown = true)
public record ForkResult(
        VmHandle vm,
        @JsonProperty("fork_ms") long forkMs,
        @JsonProperty("fork_count") long forkCount,
        @JsonProperty("fork_total_ms") long forkTotalMs) {}
