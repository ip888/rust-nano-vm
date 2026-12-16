package app.nanovm.testcontainers;

import java.time.Duration;
import java.util.Objects;
import java.util.concurrent.TimeUnit;

/** Readiness check run against a NanoVM-backed Testcontainers resource. */
@FunctionalInterface
public interface NanoVmWaitStrategy {
    void waitUntilReady(NanoVmContainer container);

    static NanoVmWaitStrategy withTimeout(Duration timeout, Duration pollInterval, Probe probe) {
        Objects.requireNonNull(timeout, "timeout");
        Objects.requireNonNull(pollInterval, "pollInterval");
        return container -> {
            long deadline = System.nanoTime() + timeout.toNanos();
            RuntimeException lastFailure = null;
            while (true) {
                long remainingNanos = deadline - System.nanoTime();
                if (remainingNanos <= 0) {
                    break;
                }
                try {
                    if (probe.isReady(container, Duration.ofNanos(remainingNanos))
                            && System.nanoTime() < deadline) {
                        return;
                    }
                } catch (RuntimeException error) {
                    lastFailure = error;
                }
                try {
                    long sleepNanos =
                            Math.max(
                                    0,
                                    Math.min(pollInterval.toNanos(), deadline - System.nanoTime()));
                    TimeUnit.NANOSECONDS.sleep(sleepNanos);
                } catch (InterruptedException error) {
                    Thread.currentThread().interrupt();
                    throw new IllegalStateException(
                            "interrupted waiting for NanoVM readiness", error);
                }
            }
            IllegalStateException failure =
                    new IllegalStateException("timed out waiting for NanoVM container readiness");
            if (lastFailure != null) {
                failure.addSuppressed(lastFailure);
            }
            throw failure;
        };
    }

    @FunctionalInterface
    interface Probe {
        boolean isReady(NanoVmContainer container, Duration remaining);
    }
}
