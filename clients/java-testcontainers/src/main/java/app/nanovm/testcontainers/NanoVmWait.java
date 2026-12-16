package app.nanovm.testcontainers;

import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.Objects;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.function.Predicate;

/** Wait strategies that use the authenticated control-plane guest proxy. */
public final class NanoVmWait {
    private NanoVmWait() {}

    public static Http forHttp(String path) {
        return new Http(path);
    }

    public static Exec forExec(String program, String... args) {
        return new Exec(program, args);
    }

    public static final class Http implements NanoVmWaitStrategy {
        private final String path;
        private int guestPort = -1;
        private Duration startupTimeout = Duration.ofSeconds(60);
        private Duration pollInterval = Duration.ofMillis(250);
        private Predicate<Integer> statusPredicate = status -> status == 200;
        private Predicate<String> responsePredicate = ignored -> true;

        private Http(String path) {
            this.path = normalizePath(path);
        }

        public Http forPort(int guestPort) {
            this.guestPort = guestPort;
            return this;
        }

        public Http withStartupTimeout(Duration timeout) {
            this.startupTimeout = requirePositive(timeout, "startupTimeout");
            return this;
        }

        public Http withPollInterval(Duration interval) {
            this.pollInterval = requirePositive(interval, "pollInterval");
            return this;
        }

        public Http forStatusCode(int statusCode) {
            this.statusPredicate = status -> status == statusCode;
            return this;
        }

        public Http forResponsePredicate(Predicate<String> predicate) {
            this.responsePredicate = Objects.requireNonNull(predicate, "predicate");
            return this;
        }

        @Override
        public void waitUntilReady(NanoVmContainer container) {
            int port = guestPort;
            if (port < 0) {
                var ports = container.getExposedPorts();
                if (ports.size() != 1) {
                    throw new IllegalStateException(
                            "HTTP wait must name a port unless exactly one guest port is exposed");
                }
                port = ports.get(0);
            }
            int selectedPort = port;
            NanoVmWaitStrategy.withTimeout(
                            startupTimeout,
                            pollInterval,
                            (target, remaining) -> {
                                HttpResponse<byte[]> response =
                                        await(
                                                target.getEndpoint(selectedPort)
                                                        .clientEndpoint()
                                                        .requestUncheckedAsync(
                                                                "GET", path, null, null),
                                                remaining);
                                return statusPredicate.test(response.statusCode())
                                        && responsePredicate.test(
                                                new String(
                                                        response.body(), StandardCharsets.UTF_8));
                            })
                    .waitUntilReady(container);
        }
    }

    public static final class Exec implements NanoVmWaitStrategy {
        private final String program;
        private final String[] args;
        private Duration startupTimeout = Duration.ofSeconds(60);
        private Duration pollInterval = Duration.ofMillis(250);

        private Exec(String program, String[] args) {
            this.program = Objects.requireNonNull(program, "program");
            this.args = args == null ? new String[0] : args.clone();
        }

        public Exec withStartupTimeout(Duration timeout) {
            this.startupTimeout = requirePositive(timeout, "startupTimeout");
            return this;
        }

        public Exec withPollInterval(Duration interval) {
            this.pollInterval = requirePositive(interval, "pollInterval");
            return this;
        }

        @Override
        public void waitUntilReady(NanoVmContainer container) {
            NanoVmWaitStrategy.withTimeout(
                            startupTimeout,
                            pollInterval,
                            (target, remaining) ->
                                    await(target.execInContainerAsync(program, args), remaining)
                                                    .exitCode()
                                            == 0)
                    .waitUntilReady(container);
        }
    }

    private static String normalizePath(String path) {
        String value = Objects.requireNonNull(path, "path");
        return value.startsWith("/") ? value : "/" + value;
    }

    private static Duration requirePositive(Duration value, String name) {
        Objects.requireNonNull(value, name);
        if (value.isZero() || value.isNegative()) {
            throw new IllegalArgumentException(name + " must be positive");
        }
        return value;
    }

    private static <T> T await(java.util.concurrent.CompletableFuture<T> future, Duration timeout) {
        try {
            return future.get(timeout.toNanos(), TimeUnit.NANOSECONDS);
        } catch (TimeoutException error) {
            future.cancel(true);
            throw new IllegalStateException("NanoVM readiness probe exceeded its timeout", error);
        } catch (InterruptedException error) {
            future.cancel(true);
            Thread.currentThread().interrupt();
            throw new IllegalStateException(
                    "interrupted waiting for NanoVM readiness probe", error);
        } catch (ExecutionException error) {
            Throwable cause = error.getCause();
            if (cause instanceof RuntimeException runtimeException) {
                throw runtimeException;
            }
            throw new IllegalStateException("NanoVM readiness probe failed", cause);
        }
    }
}
