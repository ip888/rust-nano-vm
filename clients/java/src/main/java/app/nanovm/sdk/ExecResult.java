package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;
import com.fasterxml.jackson.annotation.JsonProperty;

/** Captured result of a guest command. */
@JsonIgnoreProperties(ignoreUnknown = true)
public record ExecResult(
        @JsonProperty("exit_code") Integer exitCode,
        Integer signal,
        String stdout,
        String stderr,
        @JsonProperty("duration_ms") long durationMs) {}
