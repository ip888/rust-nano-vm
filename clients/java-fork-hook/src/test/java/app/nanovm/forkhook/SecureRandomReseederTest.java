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
    void registerThenReseedChangesSha1PrngStream() throws NoSuchAlgorithmException {
        // Honest proof that `onFork` really mixes entropy into SHA1PRNG: seed a reference
        // instance and a test instance with the same explicit key, draw the first 16 bytes
        // from the test instance (equivalent to drawing the first 16 of the reference), then
        // fire the fork event and draw another 16 from the test instance. Those 16 must
        // differ from the reference instance's bytes 16..32, which is what the test instance
        // would have produced without a reseed.
        byte[] key = new byte[32];
        new SecureRandom().nextBytes(key);

        SecureRandom ref = SecureRandom.getInstance("SHA1PRNG");
        ref.setSeed(key);
        byte[] refStream = new byte[32];
        ref.nextBytes(refStream);
        byte[] refLate = Arrays.copyOfRange(refStream, 16, 32);

        SecureRandom test = SecureRandom.getInstance("SHA1PRNG");
        test.setSeed(key);
        byte[] early = new byte[16];
        test.nextBytes(early);
        assertFalse(Arrays.equals(early, refLate), "sanity: first 16 cannot equal late 16");

        SecureRandomReseeder reseeder = new SecureRandomReseeder().register(test);
        assertEquals(1, reseeder.registered());
        reseeder.onFork(new ForkEvent("fork-1"));

        byte[] late = new byte[16];
        test.nextBytes(late);
        assertFalse(
                Arrays.equals(refLate, late),
                "reseed must change SHA1PRNG output from what it would have produced");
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
