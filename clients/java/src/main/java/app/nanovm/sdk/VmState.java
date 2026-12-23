package app.nanovm.sdk;

import com.fasterxml.jackson.annotation.JsonCreator;
import com.fasterxml.jackson.annotation.JsonEnumDefaultValue;
import com.fasterxml.jackson.annotation.JsonValue;
import java.util.Locale;

/** VM lifecycle state returned by the control plane. */
public enum VmState {
    CREATED("created"),
    RUNNING("running"),
    STOPPED("stopped"),
    @JsonEnumDefaultValue
    UNKNOWN("unknown");

    private final String wireValue;

    VmState(String wireValue) {
        this.wireValue = wireValue;
    }

    @JsonCreator
    public static VmState fromWireValue(String value) {
        if (value == null) {
            return UNKNOWN;
        }
        return switch (value.toLowerCase(Locale.ROOT)) {
            case "created" -> CREATED;
            case "running" -> RUNNING;
            case "stopped" -> STOPPED;
            default -> UNKNOWN;
        };
    }

    @JsonValue
    public String wireValue() {
        return wireValue;
    }
}
