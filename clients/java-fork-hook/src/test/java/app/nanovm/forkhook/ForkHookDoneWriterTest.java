/* SPDX-License-Identifier: Apache-2.0 OR MIT */
package app.nanovm.forkhook;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

class ForkHookDoneWriterTest {

    @Test
    void writesForkIdAtomically(@TempDir Path dir) throws IOException {
        Path ack = dir.resolve("fork_hook_done");
        ForkHookDoneWriter writer = new ForkHookDoneWriter(ack);

        writer.onFork(new ForkEvent("abc-123"));

        assertTrue(Files.isRegularFile(ack), "writer must create the ack file");
        assertEquals("abc-123", Files.readString(ack).trim());
        // The temp sibling must not be left behind on a successful move.
        assertFalse(Files.exists(dir.resolve("fork_hook_done.new")), "temp file must be moved");
    }

    @Test
    void secondForkOverwritesPreviousAck(@TempDir Path dir) throws IOException {
        Path ack = dir.resolve("fork_hook_done");
        ForkHookDoneWriter writer = new ForkHookDoneWriter(ack);

        writer.onFork(new ForkEvent("fork-1"));
        writer.onFork(new ForkEvent("fork-2"));

        assertEquals("fork-2", Files.readString(ack).trim());
    }

    @Test
    void removeStaleAckDeletesExistingFile(@TempDir Path dir) throws IOException {
        Path ack = dir.resolve("fork_hook_done");
        Files.writeString(ack, "parent-snapshot-id");
        ForkHookDoneWriter writer = new ForkHookDoneWriter(ack);

        writer.removeStaleAck();

        assertFalse(Files.exists(ack), "stale ack from parent snapshot must be cleared");
    }

    @Test
    void removeStaleAckIsNoOpWhenMissing(@TempDir Path dir) {
        Path ack = dir.resolve("fork_hook_done");
        ForkHookDoneWriter writer = new ForkHookDoneWriter(ack);
        writer.removeStaleAck();
        assertFalse(Files.exists(ack));
    }

    @Test
    void createsParentDirectoryIfMissing(@TempDir Path dir) throws IOException {
        Path ack = dir.resolve("sub/dir/fork_hook_done");
        ForkHookDoneWriter writer = new ForkHookDoneWriter(ack);

        writer.onFork(new ForkEvent("fork-xyz"));

        assertTrue(Files.isRegularFile(ack));
        assertEquals("fork-xyz", Files.readString(ack).trim());
    }

    @Test
    void onForkSwallowsIoErrorsWhenAckPathIsUnwritable(@TempDir Path dir) throws IOException {
        // Point the writer at a path whose parent cannot be created because an
        // existing regular file occupies that path. createDirectories fails and
        // the writer must fail closed: no ack file written, no throw. The
        // host-side fork_hook_timeout then fires and restore() fails closed.
        Path blocker = dir.resolve("blocker");
        Files.writeString(blocker, "not-a-directory");
        Path ack = blocker.resolve("fork_hook_done");
        ForkHookDoneWriter writer = new ForkHookDoneWriter(ack);

        // Must not throw — the whole point is to let the host-side timeout
        // decide, not to crash the fork hook.
        writer.onFork(new ForkEvent("fork-io-err"));

        assertFalse(Files.exists(ack), "no ack file must be produced on IO error");
    }

    @Test
    void firesAfterPriorListener(@TempDir Path dir) throws IOException, InterruptedException {
        // Integration shape: ForkIdWatcher fires a prior listener then the writer. The
        // writer must produce an ack whose content is the fork id the earlier
        // listener just saw.
        Path forkIdFile = dir.resolve("fork_id");
        Path ack = dir.resolve("fork_hook_done");
        ForkHookDoneWriter writer = new ForkHookDoneWriter(ack);

        java.util.concurrent.atomic.AtomicReference<String> reseeded =
                new java.util.concurrent.atomic.AtomicReference<>();
        ForkIdWatcher watcher = ForkIdWatcher.forTest(forkIdFile, java.time.Duration.ofMillis(10));
        watcher.addListener(event -> reseeded.set(event.forkId()));
        watcher.addListener(writer);
        try {
            watcher.start();
            Files.writeString(forkIdFile, "child-fork-id");
            // Poll for the ack: the watcher's thread wakes every 10 ms.
            long deadline = System.nanoTime() + java.time.Duration.ofSeconds(2).toNanos();
            while (System.nanoTime() < deadline) {
                if (Files.isRegularFile(ack)) {
                    break;
                }
                Thread.sleep(10);
            }
            assertTrue(Files.isRegularFile(ack), "writer must produce the ack within deadline");
            assertEquals("child-fork-id", reseeded.get(), "reseeder must have run first");
            assertEquals("child-fork-id", Files.readString(ack).trim());
        } finally {
            watcher.close();
        }
    }
}
