package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;
import com.fasterxml.jackson.annotation.JsonProperty;

/** Structured control-plane health response. */
@JsonIgnoreProperties(ignoreUnknown = true)
public record Health(
        boolean ok,
        String backend,
        String version,
        @JsonProperty("uptime_secs") long uptimeSeconds,
        @JsonProperty("started_at") String startedAt) {}
