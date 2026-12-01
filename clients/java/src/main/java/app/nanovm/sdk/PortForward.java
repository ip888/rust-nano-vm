package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;
import com.fasterxml.jackson.annotation.JsonProperty;

/** Guest TCP port exposed through a control-plane process-local proxy. */
@JsonIgnoreProperties(ignoreUnknown = true)
public record PortForward(
        @JsonProperty("guest_port") int guestPort,
        @JsonProperty("host_address") String hostAddress,
        @JsonProperty("host_port") int hostPort) {
    public static PortForward loopback(int guestPort, int hostPort) {
        return new PortForward(guestPort, "127.0.0.1", hostPort);
    }
}
