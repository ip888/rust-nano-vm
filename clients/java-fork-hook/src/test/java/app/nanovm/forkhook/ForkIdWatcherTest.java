/* SPDX-License-Identifier: Apache-2.0 OR MIT */
package app.nanovm.forkhook;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;
import java.security.SecureRandom;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

final class ForkIdWatcherTest {

    @Test
    void repeatedCloseDoesNotDisableNextStart(@TempDir Path tmp) throws Exception {
        Path target = tmp.resolve("fork_id");
        Files.writeString(target, "existing-id");
        for (ForkIdWatcher watcher :
                List.of(ForkIdWatcher.of(target), ForkIdWatcher.withNotifications(target))) {
            List<String> seen = new CopyOnWriteArrayList<>();
            watcher.addListener(e -> seen.add(e.forkId()));
            watcher.close();
            for (int i = 1; i <= 2; i++) {
                int expected = i;
                try (watcher) {
                    watcher.startIncludingCurrent();
                    waitUntil(() -> seen.size() == expected, Duration.ofSeconds(3));
                }
                watcher.close();
            }
            assertEquals(List.of("existing-id", "existing-id"), seen);
        }
    }

    @Test
    void notificationModeHandlesAtomicReplacementAndRestart(@TempDir Path tmp) throws Exception {
        Path target = tmp.resolve("fork_id");
        Files.writeString(target, "original");
        List<String> seen = new CopyOnWriteArrayList<>();
        ForkIdWatcher watcher =
                ForkIdWatcher.withNotifications(target).addListener(e -> seen.add(e.forkId()));
        try (watcher) {
            watcher.start();
            atomicRewrite(target, "next");
            waitUntil(() -> seen.size() == 1, Duration.ofSeconds(3));
            atomicRewrite(target, "next");
            Files.writeString(tmp.resolve("unrelated"), "ignored");
            atomicRewrite(target, "last");
            waitUntil(() -> seen.size() == 2, Duration.ofSeconds(3));
        }
        try (watcher) {
            watcher.startIncludingCurrent();
            waitUntil(() -> seen.size() == 3, Duration.ofSeconds(3));
        }
        assertEquals(List.of("next", "last", "last"), seen);
    }

    @Test
    void missingWatchDirectoryDoesNotLoseLatestId(@TempDir Path tmp) throws Exception {
        Path parent = tmp.resolve("agent");
        Path target = parent.resolve("fork_id");
        List<String> seen = new CopyOnWriteArrayList<>();
        try (ForkIdWatcher watcher = ForkIdWatcher.withNotifications(target)) {
            watcher.addListener(e -> seen.add(e.forkId()));
            watcher.start();
            Files.createDirectory(parent);
            atomicRewrite(target, "first");
            waitUntil(() -> seen.size() == 1, Duration.ofSeconds(3));
        }
        assertEquals(List.of("first"), seen);
    }

    @Test
    @org.junit.jupiter.api.condition.EnabledOnOs(org.junit.jupiter.api.condition.OS.LINUX)
    void invalidatedLinuxWatchFallsBackToPolling(@TempDir Path tmp) throws Exception {
        Path parent = Files.createDirectory(tmp.resolve("agent"));
        Path target = parent.resolve("fork_id");
        List<String> seen = new CopyOnWriteArrayList<>();
        try (ForkIdWatcher watcher = ForkIdWatcher.withNotifications(target)) {
            watcher.addListener(e -> seen.add(e.forkId()));
            watcher.start();
            waitUntil(watcher::watchingDirectory, Duration.ofSeconds(3));
            atomicRewrite(target, "first");
            waitUntil(() -> seen.size() == 1, Duration.ofSeconds(3));
            Files.delete(target);
            Files.delete(parent);
            waitUntil(() -> !watcher.watchingDirectory(), Duration.ofSeconds(3));
            Files.createDirectory(parent);
            atomicRewrite(target, "second");
            waitUntil(() -> seen.size() == 2, Duration.ofSeconds(3));
        }
        assertEquals(List.of("first", "second"), seen);
    }

    @Test
    void firesListenerOnEachAtomicRewrite(@TempDir Path tmp) throws Exception {
        Path target = tmp.resolve("fork_id");
        Files.writeString(target, "fork-0\n");

        List<String> seen = new CopyOnWriteArrayList<>();
        CountDownLatch gotTwo = new CountDownLatch(2);

        try (ForkIdWatcher w = ForkIdWatcher.forTest(target, Duration.ofMillis(5))) {
            w.addListener(
                    event -> {
                        seen.add(event.forkId());
                        gotTwo.countDown();
                    });
            w.start();
            // First state is the pre-fork value, so no listener should fire for it.
            assertEquals("fork-0", w.currentForkId());

            atomicRewrite(target, "fork-1");
            // Wait for fork-1 to be observed before writing fork-2, so the poll
            // cannot coalesce the two changes into a single read of "fork-2".
            waitUntil(() -> seen.contains("fork-1"), Duration.ofSeconds(2));
            atomicRewrite(target, "fork-2");

            assertTrue(
                    gotTwo.await(5, TimeUnit.SECONDS),
                    "listener should see both fork-1 and fork-2 within 5s");
        }
        // Order preserves the sequence of atomic rewrites.
        assertEquals(List.of("fork-1", "fork-2"), new ArrayList<>(seen));
    }

    @Test
    void absentFileIsNotAnErrorAndFirstSightFiresListener(@TempDir Path tmp) throws Exception {
        Path target = tmp.resolve("fork_id");
        List<String> seen = new CopyOnWriteArrayList<>();
        CountDownLatch firstFire = new CountDownLatch(1);

        try (ForkIdWatcher w = ForkIdWatcher.forTest(target, Duration.ofMillis(5))) {
            w.addListener(
                    event -> {
                        seen.add(event.forkId());
                        firstFire.countDown();
                    });
            w.start();
            assertNull(w.currentForkId());

            // Pre-2026-12-26 this transition was treated as "pre-fork state"
            // and did NOT fire, which meant the first fork of every snapshot
            // never reseeded (the guest-agent writes fork_id only in
            // response to NotifyFork; the golden VM never writes it, so
            // every fork starts with last == null and sees the NotifyFork
            // write as a null -> value transition). Fire on this transition.
            atomicRewrite(target, "fork-0");
            assertTrue(firstFire.await(5, TimeUnit.SECONDS), "fork-0 must fire");
            assertEquals(List.of("fork-0"), new ArrayList<>(seen));
        }
    }

    @Test
    void listenerExceptionDoesNotStopOtherListeners(@TempDir Path tmp) throws Exception {
        Path target = tmp.resolve("fork_id");
        Files.writeString(target, "fork-0\n");

        CountDownLatch bRan = new CountDownLatch(1);
        try (ForkIdWatcher w = ForkIdWatcher.forTest(target, Duration.ofMillis(5))) {
            w.addListener(
                    event -> {
                        throw new RuntimeException("boom from listener A");
                    });
            w.addListener(event -> bRan.countDown());
            w.start();
            atomicRewrite(target, "fork-1");
            assertTrue(bRan.await(5, TimeUnit.SECONDS), "listener B must run even when A threw");
        }
    }

    @Test
    void includesExistingIdOnceThenObservesReplacements(@TempDir Path tmp) throws Exception {
        Path target = tmp.resolve("fork_id");
        atomicRewrite(target, "early");
        List<String> seen = new CopyOnWriteArrayList<>();
        try (ForkIdWatcher w = ForkIdWatcher.forTest(target, Duration.ofMillis(5))) {
            w.addListener(event -> seen.add(event.forkId()));
            w.startIncludingCurrent();
            waitUntil(() -> seen.contains("early"), Duration.ofSeconds(2));
            w.startIncludingCurrent();
            atomicRewrite(target, "next");
            waitUntil(() -> seen.contains("next"), Duration.ofSeconds(2));
        }
        assertEquals(List.of("early", "next"), seen);
    }

    @Test
    void failedRecoveryCannotAcknowledgeButLaterForksCan(@TempDir Path tmp) throws Exception {
        Path target = tmp.resolve("fork_id");
        Path ack = tmp.resolve("fork_hook_done");
        CountDownLatch first = new CountDownLatch(1);
        CountDownLatch second = new CountDownLatch(1);
        List<Boolean> previousAck = new CopyOnWriteArrayList<>();
        SecureRandom rng =
                new SecureRandom() {
                    private boolean reject = true;

                    @Override
                    public void setSeed(byte[] seed) {
                        if (reject) {
                            reject = false;
                            throw new IllegalStateException("provider rejected fresh seed");
                        }
                        super.setSeed(seed);
                    }
                };
        try (ForkIdWatcher w = ForkIdWatcher.forTest(target, Duration.ofMillis(5))) {
            w.addListener(new SecureRandomReseeder().register(rng));
            w.addListener(
                    event -> {
                        // At this point the previous event has finished all callbacks.
                        previousAck.add(Files.exists(ack));
                        if (event.forkId().equals("provider-failure")) {
                            first.countDown();
                        } else if (event.forkId().equals("application-failure")) {
                            second.countDown();
                            throw new IllegalStateException("reconnect failed");
                        }
                    });
            w.addListener(new ForkHookDoneWriter(ack));
            w.start();
            atomicRewrite(target, "provider-failure");
            assertTrue(first.await(2, TimeUnit.SECONDS));
            atomicRewrite(target, "application-failure");
            assertTrue(second.await(2, TimeUnit.SECONDS));
            atomicRewrite(target, "recovered");
            waitUntil(() -> previousAck.size() == 3 && Files.exists(ack), Duration.ofSeconds(2));
            assertEquals(List.of(false, false, false), previousAck);
            assertEquals("recovered", Files.readString(ack));
        }
    }

    @Test
    void doubleStartIsHarmless(@TempDir Path tmp) throws Exception {
        Path target = tmp.resolve("fork_id");
        Files.writeString(target, "fork-0\n");

        try (ForkIdWatcher w = ForkIdWatcher.forTest(target, Duration.ofMillis(5))) {
            w.start();
            w.start();
            assertEquals("fork-0", w.currentForkId());
        }
    }

    private static void waitUntil(java.util.function.BooleanSupplier cond, Duration timeout)
            throws InterruptedException {
        long deadline = System.nanoTime() + timeout.toNanos();
        while (System.nanoTime() < deadline) {
            if (cond.getAsBoolean()) return;
            Thread.sleep(5);
        }
        assertTrue(cond.getAsBoolean(), "watcher did not complete before timeout");
    }

    private static void atomicRewrite(Path target, String content) throws IOException {
        Path tmp =
                target.resolveSibling(
                        target.getFileName().toString() + ".new-" + System.nanoTime());
        Files.writeString(tmp, content + "\n");
        Files.move(
                tmp, target, StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING);
    }
}
