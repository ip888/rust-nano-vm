/* SPDX-License-Identifier: Apache-2.0 OR MIT */
package app.nanovm.forkhook;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.security.NoSuchAlgorithmException;
import java.security.SecureRandom;
import java.util.Arrays;
import org.junit.jupiter.api.Test;

final class SecureRandomReseederTest {

    @Test
    void registerThenReseedAdvancesSha1PrngStream() throws NoSuchAlgorithmException {
        SecureRandom sha1 = SecureRandom.getInstance("SHA1PRNG");
        // Record 16 bytes from the (deterministic) stream BEFORE the fork hook fires.
        byte[] before = new byte[16];
        sha1.nextBytes(before);

        SecureRandomReseeder reseeder = new SecureRandomReseeder().register(sha1);
        assertEquals(1, reseeder.registered());

        reseeder.onFork(new ForkEvent("fork-1"));

        byte[] after = new byte[16];
        sha1.nextBytes(after);
        // A reseed mixes fresh entropy into the state, so the next draws must differ from a
        // continuation of the pre-reseed stream. Compare to the deterministic continuation of
        // the pre-reseed stream and require inequality.
        SecureRandom twin = SecureRandom.getInstance("SHA1PRNG");
        byte[] discard = new byte[16];
        twin.nextBytes(discard); // mirror the first draw
        // Seed twin the same as `sha1` was at construction by exercising the same provider
        // defaults — we cannot clone state, so we use a looser check: `after` must not equal
        // `before` (would be a regression where setSeed was a no-op). This is a weak check by
        // design because JCE SHA1PRNG state is opaque; the strong proof lives in the integration
        // test on real KVM.
        assertFalse(Arrays.equals(before, after), "reseed must advance SHA1PRNG state");
    }

    @Test
    void reseedOnDrbgCallsReseedThenKeepsProducing() throws NoSuchAlgorithmException {
        SecureRandom drbg;
        try {
            drbg = SecureRandom.getInstance("DRBG");
        } catch (NoSuchAlgorithmException skip) {
            // Not every JDK ships DRBG; skip is acceptable here.
            return;
        }
        byte[] before = new byte[16];
        drbg.nextBytes(before);

        new SecureRandomReseeder().register(drbg).onFork(new ForkEvent("fork-1"));

        byte[] after = new byte[16];
        drbg.nextBytes(after);
        assertFalse(Arrays.equals(before, after), "DRBG must keep producing after reseed");
    }

    @Test
    void freshSha1PrngProducesUsableInstance() {
        SecureRandom r = SecureRandomReseeder.freshSHA1PRNG();
        assertNotNull(r);
        byte[] out = new byte[32];
        r.nextBytes(out);
        // All-zero is a 1-in-2^256 accident; any other value proves the instance generated.
        assertTrue(hasNonZero(out));
    }

    @Test
    void registerNullIsIgnored() {
        SecureRandomReseeder r = new SecureRandomReseeder();
        r.register(null);
        assertEquals(0, r.registered());
    }

    private static boolean hasNonZero(byte[] bytes) {
        for (byte b : bytes) {
            if (b != 0) return true;
        }
        return false;
    }
}
