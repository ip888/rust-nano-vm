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
import org.springframework.web.bind.annotation.RequestMapping;
import org.springframework.web.bind.annotation.RequestMethod;
import org.springframework.web.bind.annotation.RestController;

/**
 * Minimal Spring Boot web application that logs {@code SecureRandom} output on startup and on
 * every fork event. Used by {@code docs/java-fork-entropy-verify.md} to prove on real KVM that
 * two forks of one warmed snapshot see different {@code SHA1PRNG} bytes.
 *
 * <p>Web application type is deliberate: the nanovm fork hook's watcher thread is a daemon
 * thread, so an app with no non-daemon work exits the moment {@code main} returns, which happens
 * ~0.2 s after startup. The embedded Tomcat on port 8080 keeps the JVM alive AND satisfies the
 * guest-side {@code warmup.sh} TCP-open check. For the same reason the module depends on
 * {@code spring-boot-starter-actuator}: {@code warmup.sh} waits for {@code /actuator/health} to
 * return 200 before taking the warm snapshot.
 *
 * <p>Logs are written to stdout, which the guest-agent forwards to the serial console. Lines are
 * prefixed with {@code NANOVM_ENTROPY_PROBE} so the host-side verification procedure can grep
 * them out of the serial dump written by {@code nanovm-jvm-bench --serial-dump-dir}.
 */
@SpringBootApplication
@RestController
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

    /**
     * The real {@code warmup.sh} drives Petclinic URLs like {@code /vets}, {@code /owners} after
     * {@code /actuator/health} is 200. Return 200 for every non-actuator path so the same script
     * works against the probe with no edits.
     */
    @RequestMapping(value = "/**", method = RequestMethod.GET)
    public String ok() {
        return "nanovm-entropy-probe ok";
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
