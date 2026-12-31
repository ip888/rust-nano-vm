/* SPDX-License-Identifier: Apache-2.0 OR MIT */
package app.nanovm.forkhook;

/**
 * Callback invoked once per fork, after the guest-agent has written the new {@code fork_id} to
 * {@code /run/nanovm/fork_id}. Listeners are called on the watcher thread; they should return
 * quickly and not throw. An exception escaping a listener is logged by the watcher but does not
 * stop other recovery listeners from running. The watcher withholds the {@link ForkHookDoneWriter}
 * acknowledgment for that event if any listener throws.
 */
@FunctionalInterface
public interface ForkListener {
    void onFork(ForkEvent event);
}
