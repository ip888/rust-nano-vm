/* SPDX-License-Identifier: Apache-2.0 OR MIT */
package app.nanovm.forkhook;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.AtomicMoveNotSupportedException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;

/**
 * Writes {@code /run/nanovm/fork_hook_done} with the current {@code fork_id} after every earlier
 * {@link ForkListener} on the watcher has returned. The host-side engine's {@code
 * WaitForForkHookDone} RPC polls this file and lets {@code restore()} bind port-forward listeners
 * only when its trimmed content equals the fork id it just advertised through {@code NotifyFork}.
 * See {@code docs/fork-entropy-design.md} §7 for the full gate.
 *
 * <p>Register this writer directly with {@link ForkIdWatcher}. The watcher runs it only after all
 * recovery listeners return successfully. A wrapper that calls the writer manually bypasses this
 * ordering. The Spring Boot starter registers the writer directly.
 *
 * <p>Write is atomic (temp file + {@code move}) so a concurrent agent-side read never sees a torn
 * half-write. On IO error the listener logs to stderr and returns — the host-side {@code
 * fork_hook_timeout} will then fire and {@code restore()} will fail closed, which is the correct
 * safety fallback.
 */
public final class ForkHookDoneWriter implements ForkListener {
    /** Default ack-file path; matches {@code NANOVM_AGENT_FORK_HOOK_DONE_PATH} in guest-agent. */
    public static final String DEFAULT_PATH = "/run/nanovm/fork_hook_done";

    private final Path path;

    public ForkHookDoneWriter() {
        this(Path.of(DEFAULT_PATH));
    }

    public ForkHookDoneWriter(Path path) {
        this.path = path;
    }

    /** The file this writer writes; useful for tests. */
    public Path path() {
        return path;
    }

    /**
     * Remove any ack left over from the parent snapshot's tmpfs. Intended to run once, in the
     * parent JVM at starter bean creation, before the first snapshot: forked children do not re-run
     * Spring bean factories, so this is NOT a defense against a child-side crash. The real guard
     * against a stale ack satisfying a child's wait is the guest-agent handler, which only accepts
     * an ack whose trimmed content equals the requested {@code fork_id}. Safe to call when the file
     * does not exist.
     */
    public void removeStaleAck() {
        try {
            Files.deleteIfExists(path);
        } catch (IOException ex) {
            System.err.println(
                    "nanovm fork-hook-done writer: removeStaleAck failed for "
                            + path
                            + ": "
                            + ex.getMessage());
        }
    }

    @Override
    public void onFork(ForkEvent event) {
        String forkId = event.forkId();
        Path parent = path.getParent();
        try {
            if (parent != null) {
                Files.createDirectories(parent);
            }
            Path tmp =
                    parent == null
                            ? Path.of(path + ".new")
                            : parent.resolve(path.getFileName() + ".new");
            Files.write(tmp, forkId.getBytes(StandardCharsets.UTF_8));
            try {
                Files.move(
                        tmp,
                        path,
                        StandardCopyOption.ATOMIC_MOVE,
                        StandardCopyOption.REPLACE_EXISTING);
            } catch (AtomicMoveNotSupportedException ex) {
                // Fall back to a non-atomic replace. On the same filesystem (tmpfs under
                // /run/nanovm/) ATOMIC_MOVE is supported; this branch is defense in depth
                // for weird test filesystems.
                Files.move(tmp, path, StandardCopyOption.REPLACE_EXISTING);
            }
        } catch (IOException ex) {
            System.err.println(
                    "nanovm fork-hook-done writer: failed to write "
                            + path
                            + " for fork_id="
                            + forkId
                            + ": "
                            + ex.getMessage());
        }
    }
}
