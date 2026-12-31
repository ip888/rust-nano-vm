/* SPDX-License-Identifier: Apache-2.0 OR MIT */
package app.nanovm.forkhook;

import java.security.DrbgParameters;
import java.security.NoSuchAlgorithmException;
import java.security.SecureRandom;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;

/**
 * Re-seeds {@link SecureRandom} instances the application registered with it when a fork
 * notification fires. The per-algorithm actions follow {@code docs/fork-entropy-design.md}:
 *
 * <ul>
 *   <li>{@code NativePRNG*} — no action needed; the underlying read from {@code /dev/urandom}
 *       happens on demand. Still re-seeded with 32 bytes to force a draw.
 *   <li>{@code SHA1PRNG} — snapshot captures the SHA-1 state, so a fresh seed would mix with stale
 *       state. Returning a replacement instance is the only safe fix; callers that keep a handle to
 *       a SHA1PRNG are responsible for swapping it (see {@link #freshSHA1PRNG()}). The reseeder
 *       calls {@link SecureRandom#setSeed(byte[])} with 32 fresh bytes as a best-effort fallback
 *       for instances we cannot replace.
 *   <li>{@code DRBG} — JDK 9+ supports an in-place reseed via {@link SecureRandom#reseed()}, which
 *       pulls fresh entropy from the configured entropy source. Called here when the instance
 *       supports it.
 *   <li>Everything else — {@link SecureRandom#setSeed(byte[])} with 32 fresh bytes mixed into the
 *       existing state.
 * </ul>
 *
 * <p>Fresh entropy comes from {@link SecureRandom#getInstanceStrong()}, which on Linux resolves to
 * {@code NativePRNGBlocking} / {@code /dev/random}. After the host-side {@code ReseedEntropy} RPC
 * has landed, that pool is already the post-fork kernel CRNG, so a single call gives us bytes that
 * no other fork of the same snapshot has seen.
 *
 * <p>This class is thread-safe. Register as many instances as you have long-lived {@code
 * SecureRandom}s; registrations added after a fork fires affect only subsequent forks.
 */
public final class SecureRandomReseeder implements ForkListener {
    private static final int FRESH_SEED_BYTES = 32;

    private final List<SecureRandom> instances = new CopyOnWriteArrayList<>();

    /** Register a {@link SecureRandom} to be re-seeded on each fork. */
    public SecureRandomReseeder register(SecureRandom instance) {
        if (instance != null) {
            instances.add(instance);
        }
        return this;
    }

    /** Current count of registered instances; useful for tests and sanity checks. */
    public int registered() {
        return instances.size();
    }

    @Override
    public void onFork(ForkEvent event) {
        byte[] fresh = freshSeed();
        for (SecureRandom r : instances) {
            reseedOne(r, fresh);
        }
    }

    private static void reseedOne(SecureRandom r, byte[] fresh) {
        if ("DRBG".equalsIgnoreCase(r.getAlgorithm())) {
            try {
                r.reseed();
                return;
            } catch (RuntimeException ex) {
                // Provider does not support reseed, or rejected a reseed request — fall
                // through to setSeed and keep going so other registered instances still get
                // re-seeded. We intentionally catch RuntimeException rather than only
                // UnsupportedOperationException because non-default DRBG providers have been
                // seen to throw IllegalStateException and ProviderException here.
            }
        }
        r.setSeed(fresh);
    }

    /** Build a fresh {@link SecureRandom} for callers that want to replace a SHA1PRNG. */
    public static SecureRandom freshSHA1PRNG() {
        try {
            SecureRandom r = SecureRandom.getInstance("SHA1PRNG");
            r.setSeed(freshSeed());
            return r;
        } catch (NoSuchAlgorithmException ex) {
            throw new IllegalStateException("SHA1PRNG provider missing from this JDK", ex);
        }
    }

    /** Build a fresh DRBG that reseeds on demand; a drop-in replacement for cached DRBGs. */
    public static SecureRandom freshDRBG() {
        try {
            return SecureRandom.getInstance(
                    "DRBG",
                    (java.security.SecureRandomParameters)
                            DrbgParameters.instantiation(
                                    256, DrbgParameters.Capability.PR_AND_RESEED, null));
        } catch (NoSuchAlgorithmException | IllegalArgumentException ex) {
            // Older JDK or unusual provider — fall back to getInstanceStrong.
            try {
                return SecureRandom.getInstanceStrong();
            } catch (NoSuchAlgorithmException inner) {
                throw new IllegalStateException(
                        "no strong SecureRandom provider available on this JDK", inner);
            }
        }
    }

    private static byte[] freshSeed() {
        try {
            byte[] out = new byte[FRESH_SEED_BYTES];
            SecureRandom.getInstanceStrong().nextBytes(out);
            return out;
        } catch (NoSuchAlgorithmException ex) {
            throw new IllegalStateException(
                    "no strong SecureRandom provider available on this JDK", ex);
        }
    }
}
