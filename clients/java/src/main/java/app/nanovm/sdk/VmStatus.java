package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;

/** Current VM state returned by the state endpoint. */
@JsonIgnoreProperties(ignoreUnknown = true)
public record VmStatus(long id, String display, VmState state) {
    public VmStatus {
        state = state == null ? VmState.UNKNOWN : state;
    }
}
