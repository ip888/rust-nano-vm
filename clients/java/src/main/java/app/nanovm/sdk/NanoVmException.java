package app.nanovm.sdk;

import java.time.Duration;
import java.util.Optional;

/** Failure returned by the NanoVM control plane or the local HTTP transport. */
public final class NanoVmException extends RuntimeException {
    private final int statusCode;
    private final String code;
    private final Duration retryAfter;

    NanoVmException(String message, Throwable cause) {
        this(0, "transport_error", message, null, cause);
    }

    NanoVmException(
            int statusCode, String code, String message, Duration retryAfter, Throwable cause) {
        super(message, cause);
        this.statusCode = statusCode;
        this.code = code;
        this.retryAfter = retryAfter;
    }

    public int statusCode() {
        return statusCode;
    }

    public String code() {
        return code;
    }

    public Optional<Duration> retryAfter() {
        return Optional.ofNullable(retryAfter);
    }

    public boolean isTransportError() {
        return statusCode == 0;
    }
}
