package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonValue;

/** Virtio network backend selected when a VM is created. */
public enum NetBackend {
    MOCK("mock"),
    SMOLTCP("smoltcp");

    private final String wireValue;

    NetBackend(String wireValue) {
        this.wireValue = wireValue;
    }

    @JsonValue
    public String wireValue() {
        return wireValue;
    }
}
