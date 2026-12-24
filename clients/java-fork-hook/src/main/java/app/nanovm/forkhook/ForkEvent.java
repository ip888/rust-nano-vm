/* SPDX-License-Identifier: Apache-2.0 OR MIT */
package app.nanovm.forkhook;

import java.util.Objects;

/**
 * One fork notification. Carries the new {@code fork_id} as written by the guest-agent to {@code
 * /run/nanovm/fork_id} after {@code NotifyFork} lands. {@code fork_id} is the host-generated UUID
 * for this fork (see {@code docs/fork-entropy-design.md}); it is unique per fork of a given
 * snapshot, so listeners can key seeds or caches on it.
 */
public final class ForkEvent {
    private final String forkId;

    public ForkEvent(String forkId) {
        this.forkId = Objects.requireNonNull(forkId, "forkId");
    }

    public String forkId() {
        return forkId;
    }

    @Override
    public String toString() {
        return "ForkEvent[" + forkId + "]";
    }
}
