/* SPDX-License-Identifier: Apache-2.0 OR MIT */
package app.nanovm.forkhook.probe;

import app.nanovm.forkhook.ForkEvent;
import app.nanovm.forkhook.ForkListener;
import java.security.NoSuchAlgorithmException;
import java.security.SecureRandom;
import org.springframework.boot.ApplicationRunner;
import org.springframework.boot.SpringApplication;
import org.springframework.boot.autoconfigure.SpringBootApplication;
import org.springframework.context.annotation.Bean;

/**
 * Minimal Spring Boot application that logs {@code SecureRandom} output on startup and on every
 * fork event. Used by {@code docs/java-fork-entropy-verify.md} to prove on real KVM that two forks
 * of one warmed snapshot see different {@code SHA1PRNG} bytes.
 *
 * <p>Logs are written to stdout, which the guest-agent forwards to the serial console. Lines are
 * prefixed with {@code NANOVM_ENTROPY_PROBE} so the host-side verification script can grep them
 * out of the collected log directory.
 */
@SpringBootApplication
public class EntropyProbeApplication {

    public static void main(String[] args) {
        SpringApplication.run(EntropyProbeApplication.class, args);
    }

    /** Default-provider {@code SecureRandom}; on Linux usually resolves to {@code NativePRNG}. */
    @Bean
    SecureRandom defaultRandom() {
        return new SecureRandom();
    }

    /**
     * Cached {@code SHA1PRNG}. This is the algorithm whose state the snapshot captures; without
     * the fork-hook reseed, two forks would hand out byte-identical bytes from this instance.
     */
    @Bean
    SecureRandom sha1PrngRandom() {
        try {
            return SecureRandom.getInstance("SHA1PRNG");
        } catch (NoSuchAlgorithmException ex) {
            throw new IllegalStateException("SHA1PRNG missing from this JDK", ex);
        }
    }

    @Bean
    ApplicationRunner logInitial(SecureRandom defaultRandom, SecureRandom sha1PrngRandom) {
        return args -> {
            dump("initial", "default", defaultRandom);
            dump("initial", "sha1prng", sha1PrngRandom);
        };
    }

    @Bean
    ForkListener logOnFork(SecureRandom defaultRandom, SecureRandom sha1PrngRandom) {
        return (ForkEvent event) -> {
            dump("fork=" + event.forkId(), "default", defaultRandom);
            dump("fork=" + event.forkId(), "sha1prng", sha1PrngRandom);
        };
    }

    private static void dump(String tag, String provider, SecureRandom r) {
        byte[] b = new byte[32];
        r.nextBytes(b);
        StringBuilder sb = new StringBuilder(64);
        for (byte x : b) {
            sb.append(String.format("%02x", x));
        }
        System.out.println(
                "NANOVM_ENTROPY_PROBE tag=" + tag + " provider=" + provider + " hex=" + sb);
    }
}
