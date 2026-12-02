package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;
import java.util.List;

/** The VM identity, current state, and currently advertised endpoints. */
@JsonIgnoreProperties(ignoreUnknown = true)
public record VmHandle(long id, String display, VmState state, List<VmEndpoint> endpoints) {
    public VmHandle {
        endpoints = endpoints == null ? List.of() : List.copyOf(endpoints);
        state = state == null ? VmState.UNKNOWN : state;
    }

    public VmEndpoint endpoint(int guestPort) {
        return endpoints.stream()
                .filter(endpoint -> endpoint.guestPort() == guestPort)
                .findFirst()
                .orElseThrow(
                        () ->
                                new IllegalArgumentException(
                                        "VM " + id + " does not expose guest port " + guestPort));
    }
}
