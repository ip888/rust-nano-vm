package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;
import com.fasterxml.jackson.annotation.JsonProperty;

/** A guest port forwarded through the authenticated control-plane proxy. */
@JsonIgnoreProperties(ignoreUnknown = true)
public record VmEndpoint(
        @JsonProperty("guest_port") int guestPort,
        @JsonProperty("host_address") String hostAddress,
        @JsonProperty("host_port") int hostPort) {}
