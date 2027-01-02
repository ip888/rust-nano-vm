/* SPDX-License-Identifier: Apache-2.0 OR MIT */
package app.nanovm.forkhook;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardWatchEventKinds;
import java.nio.file.WatchKey;
import java.nio.file.WatchService;
import java.time.Duration;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicReference;

/**
 * Watches the {@code fork_id} file written by the nanovm guest-agent and fires {@link
 * ForkListener}s when its contents change. By default it watches {@code /run/nanovm/fork_id};
 * override with {@code -Dnanovm.forkIdPath=...} or by passing a path to {@link #of(Path)}.
 *
 * <p>The guest agent replaces the file atomically. Polling observes the latest ID and may coalesce
 * multiple replacements between polls. Wait for a matching acknowledgment if work depends on the
 * listeners having finished.
 *
 * <p>This class is thread-safe. {@link #start()} spawns one daemon thread; {@link #close()} stops
 * it and joins. Listeners added after {@code start()} begin receiving the next fork.
 */
public final class ForkIdWatcher implements AutoCloseable {
    /** Default guest-agent fork-id path; see {@code crates/guest-agent/src/main.rs}. */
    public static final String DEFAULT_PATH = "/run/nanovm/fork_id";

    private static final Duration DEFAULT_POLL = Duration.ofMillis(50);

    /**
     * Hard cap on the fork-id file size. The guest-agent writes a UUID (~36 bytes) and caps the
     * content itself; this second cap protects the JVM from a stuck or corrupt writer handing us an
     * unbounded file.
     */
    private static final long MAX_FORK_ID_FILE_BYTES = 4096;

    private final Path path;
    private final Duration pollInterval;
    private final boolean notifications;
    private final List<ForkListener> listeners = new CopyOnWriteArrayList<>();
    private final AtomicReference<String> last = new AtomicReference<>();
    private volatile Thread worker;
    private volatile boolean stopped;
    private volatile boolean watchingDirectory;

    /** Observable registration state for lifecycle tests, never an acknowledgment. */
    boolean watchingDirectory() {
        return watchingDirectory;
    }

    private ForkIdWatcher(Path path, Duration pollInterval) {
        this(path, pollInterval, false);
    }

    private ForkIdWatcher(Path path, Duration pollInterval, boolean notifications) {
        this.notifications = notifications;
        this.path = path;
        this.pollInterval = pollInterval;
    }

    /** Watch the system default path (honours {@code -Dnanovm.forkIdPath}). */
    public static ForkIdWatcher ofDefault() {
        String override = System.getProperty("nanovm.forkIdPath");
        return of(Path.of(override != null ? override : DEFAULT_PATH));
    }

    /**
     * Opt in to directory notifications as a wake-up hint. Still check the latest ID every 50 ms
     * when idle. Missing directories and unsupported watches fall back to polling. This may create
     * an extra provider thread and file descriptors in the guest.
     */
    public static ForkIdWatcher withNotifications(Path path) {
        return new ForkIdWatcher(path, DEFAULT_POLL, true);
    }

    /** Watch a specific file. */
    public static ForkIdWatcher of(Path path) {
        return new ForkIdWatcher(path, DEFAULT_POLL);
    }

    /**
     * Watch a specific file with an explicit poll interval. Intended for integrations that need to
     * expose the interval as a configuration knob (for example the Spring Boot starter); production
     * code can stay on {@link #of(Path)} and get the vetted 50 ms default.
     */
    public static ForkIdWatcher of(Path path, Duration pollInterval) {
        if (pollInterval == null || pollInterval.isZero() || pollInterval.isNegative()) {
            throw new IllegalArgumentException("pollInterval must be positive");
        }
        return new ForkIdWatcher(path, pollInterval);
    }

    /** Only visible for tests: use a shorter poll interval than production. */
    static ForkIdWatcher forTest(Path path, Duration pollInterval) {
        return new ForkIdWatcher(path, pollInterval);
    }

    /** Register a listener. Returns {@code this} for chaining. */
    public ForkIdWatcher addListener(ForkListener listener) {
        listeners.add(listener);
        return this;
    }

    /**
     * Start the watcher thread. The first observed id is recorded without firing listeners (it is
     * the pre-fork state, not a change). Idempotent: calling twice does nothing.
     */
    public void start() {
        start(false);
    }

    /**
     * Start with no baseline so the first readable ID fires an event even if the agent published it
     * before this JVM started watching. Register listeners first. A fresh start after close can
     * deliver the same ID again. Repeated starts while running are harmless.
     */
    public void startIncludingCurrent() {
        start(true);
    }

    private synchronized void start(boolean includeCurrent) {
        if (worker != null) {
            return;
        }
        last.set(includeCurrent ? null : readOrNull(path));
        Thread t =
                new Thread(
                        this::runLoop, "nanovm-fork-id-watcher-" + System.identityHashCode(this));
        t.setDaemon(true);
        worker = t;
        t.start();
    }

    /** Current value of the fork id, or {@code null} if the file has never been seen. */
    public String currentForkId() {
        return last.get();
    }

    /**
     * Stop the watcher thread and release the worker handle. Safe to call more than once. If the
     * join succeeds within two seconds the watcher becomes reusable — a later {@link #start()}
     * spawns a fresh thread. If the old worker is still alive after the join (a listener that
     * blocks longer than two seconds, or an interrupted join), {@code stopped} stays {@code true}
     * and {@code worker} is NOT cleared, so a later {@code start()} is a no-op rather than spawning
     * a second thread that would race the straggler for {@code last} and fire duplicate {@link
     * ForkEvent}s against the listener list.
     */
    @Override
    public synchronized void close() {
        Thread t = worker;
        if (t == null) {
            return;
        }
        stopped = true;
        t.interrupt();
        try {
            t.join(Duration.ofSeconds(2).toMillis());
        } catch (InterruptedException ex) {
            Thread.currentThread().interrupt();
            return;
        }
        if (!t.isAlive()) {
            worker = null;
            stopped = false;
        }
    }

    private void runLoop() {
        try {
            if (notifications) {
                try (WatchService watch = path.getFileSystem().newWatchService()) {
                    Path parent = path.toAbsolutePath().getParent();
                    if (parent != null) {
                        parent.register(
                                watch,
                                StandardWatchEventKinds.ENTRY_CREATE,
                                StandardWatchEventKinds.ENTRY_MODIFY);
                        watchingDirectory = true;
                        try {
                            observeChanges(watch);
                        } finally {
                            watchingDirectory = false;
                        }
                    }
                } catch (IOException
                        | UnsupportedOperationException
                        | SecurityException unavailable) {
                    // The directory can be missing during boot. Poll without a watch.
                }
            }
            observeChanges(null);
        } catch (InterruptedException ex) {
            Thread.currentThread().interrupt();
        }
    }

    private void observeChanges(WatchService watch) throws InterruptedException {
        long pollNanos = pollInterval.toNanos();
        while (!stopped) {
            String current = readOrNull(path);
            if (current != null) {
                String prev = last.getAndUpdate(p -> current);
                // Fire on any observed change, including null -> value. The
                // golden VM has no fork_id on disk (the agent only writes it
                // in response to NotifyFork); every restored fork starts with
                // last == null and observes its first fork_id as a null ->
                // value transition. Pre-2026-12-26 this branch required
                // prev != null, which meant the very first fork of every
                // snapshot was never reseeded (G4 regression caught by the
                // entropy-probe integration test).
                if (!current.equals(prev)) {
                    fire(new ForkEvent(current));
                }
            }
            if (watch == null) {
                TimeUnit.NANOSECONDS.sleep(pollNanos);
            } else {
                WatchKey key = watch.poll(pollNanos, TimeUnit.NANOSECONDS);
                if (key != null) {
                    // Trust only the bounded file read, including on event overflow.
                    key.pollEvents();
                    if (!key.reset()) {
                        return; // Directory removed. Close the watch and resume polling.
                    }
                }
            }
        }
    }

    private void fire(ForkEvent event) {
        // Freeze the listener set for both phases. A failure must not prevent other recovery
        // listeners from running, but it must prevent the host from accepting this fork.
        ForkListener[] batch = listeners.toArray(ForkListener[]::new);
        boolean successful = true;
        for (ForkListener listener : batch) {
            if (!(listener instanceof ForkHookDoneWriter)) {
                successful &= invoke(listener, event);
            }
        }
        if (successful) {
            for (ForkListener listener : batch) {
                if (listener instanceof ForkHookDoneWriter) {
                    invoke(listener, event);
                }
            }
        }
    }

    private static boolean invoke(ForkListener listener, ForkEvent event) {
        try {
            listener.onFork(event);
            return true;
        } catch (Throwable t) {
            System.err.println(
                    "nanovm fork hook: listener "
                            + listener.getClass().getName()
                            + " threw "
                            + t.getClass().getName()
                            + ": "
                            + t.getMessage());
            return false;
        }
    }

    private static String readOrNull(Path p) {
        try {
            if (!Files.isRegularFile(p)) {
                return null;
            }
            if (Files.size(p) > MAX_FORK_ID_FILE_BYTES) {
                return null;
            }
            String s = Files.readString(p).trim();
            return s.isEmpty() ? null : s;
        } catch (IOException ex) {
            return null;
        }
    }
}
