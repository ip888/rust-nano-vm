/* SPDX-License-Identifier: Apache-2.0 OR MIT */
package app.nanovm.forkhook.springboot;

import app.nanovm.forkhook.ForkIdWatcher;
import app.nanovm.forkhook.SecureRandomReseeder;
import java.time.Duration;
import org.springframework.boot.context.properties.ConfigurationProperties;

/**
 * Configuration for the nanovm fork-hook auto-configuration. Bind under {@code nanovm.fork-hook} in
 * {@code application.properties} / {@code application.yml}.
 */
@ConfigurationProperties(prefix = "nanovm.fork-hook")
public class NanoVmForkHookProperties {

    /**
     * Whether the auto-configuration is active. Default {@code true}; set to {@code false} to
     * disable the watcher without removing the starter from the classpath.
     */
    private boolean enabled = true;

    /**
     * Path of the fork-id file written by the nanovm guest-agent. Defaults to {@link
     * ForkIdWatcher#DEFAULT_PATH} ({@code /run/nanovm/fork_id}). The {@code -Dnanovm.forkIdPath}
     * system property, when set, wins over this value.
     */
    private String path;

    /**
     * Poll interval for the watcher. Defaults to the watcher's own default (50 ms). Shorter values
     * reduce the window during which a freshly-forked JVM uses captured PRNG state, at the cost of
     * one extra {@code stat(2)} per interval on the hot path.
     */
    private Duration pollInterval;

    /**
     * Automatically register every {@code SecureRandom} bean in the application context with the
     * reseeder. Default {@code true}. Set to {@code false} if you want to register instances
     * manually (for example, to exclude a specific RNG that must stay deterministic in tests).
     *
     * <p>Beans are discovered at starter bean-creation time with {@code getBeansOfType}, so
     * {@code @Lazy}, prototype-scoped, and dynamically-registered {@code SecureRandom} beans are
     * not picked up. Register those manually against the autowired {@link SecureRandomReseeder}
     * from your own {@code @PostConstruct} or {@code @EventListener(ContextRefreshedEvent.class)}.
     */
    private boolean autoRegisterSecureRandomBeans = true;

    public boolean isEnabled() {
        return enabled;
    }

    public void setEnabled(boolean enabled) {
        this.enabled = enabled;
    }

    public String getPath() {
        return path;
    }

    public void setPath(String path) {
        this.path = path;
    }

    public Duration getPollInterval() {
        return pollInterval;
    }

    public void setPollInterval(Duration pollInterval) {
        this.pollInterval = pollInterval;
    }

    public boolean isAutoRegisterSecureRandomBeans() {
        return autoRegisterSecureRandomBeans;
    }

    public void setAutoRegisterSecureRandomBeans(boolean autoRegisterSecureRandomBeans) {
        this.autoRegisterSecureRandomBeans = autoRegisterSecureRandomBeans;
    }
}
