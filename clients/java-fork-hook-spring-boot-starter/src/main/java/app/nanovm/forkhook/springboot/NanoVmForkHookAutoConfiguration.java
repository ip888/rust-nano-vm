/* SPDX-License-Identifier: Apache-2.0 OR MIT */
package app.nanovm.forkhook.springboot;

import app.nanovm.forkhook.ForkIdWatcher;
import app.nanovm.forkhook.ForkListener;
import app.nanovm.forkhook.SecureRandomReseeder;
import java.nio.file.Path;
import java.security.SecureRandom;
import java.util.Map;
import org.springframework.beans.factory.ObjectProvider;
import org.springframework.boot.autoconfigure.AutoConfiguration;
import org.springframework.boot.autoconfigure.condition.ConditionalOnClass;
import org.springframework.boot.autoconfigure.condition.ConditionalOnMissingBean;
import org.springframework.boot.autoconfigure.condition.ConditionalOnProperty;
import org.springframework.boot.context.properties.EnableConfigurationProperties;
import org.springframework.context.ApplicationContext;
import org.springframework.context.annotation.Bean;
import org.springframework.context.event.ContextRefreshedEvent;
import org.springframework.context.event.EventListener;

/**
 * Auto-configuration for the nanovm Java fork hook. Enabled when {@link ForkIdWatcher} is on the
 * classpath and {@code nanovm.fork-hook.enabled} is not explicitly {@code false}. Starts the
 * watcher after the application context has refreshed, so bean wiring is complete before any fork
 * event can fire.
 */
@AutoConfiguration
@ConditionalOnClass(ForkIdWatcher.class)
@ConditionalOnProperty(
        prefix = "nanovm.fork-hook",
        name = "enabled",
        havingValue = "true",
        matchIfMissing = true)
@EnableConfigurationProperties(NanoVmForkHookProperties.class)
public class NanoVmForkHookAutoConfiguration {

    @Bean
    @ConditionalOnMissingBean
    public SecureRandomReseeder nanoVmSecureRandomReseeder(
            ApplicationContext context, NanoVmForkHookProperties props) {
        SecureRandomReseeder reseeder = new SecureRandomReseeder();
        if (props.isAutoRegisterSecureRandomBeans()) {
            Map<String, SecureRandom> beans = context.getBeansOfType(SecureRandom.class);
            for (SecureRandom r : beans.values()) {
                reseeder.register(r);
            }
        }
        return reseeder;
    }

    @Bean(destroyMethod = "close")
    @ConditionalOnMissingBean
    public ForkIdWatcher nanoVmForkIdWatcher(
            NanoVmForkHookProperties props,
            SecureRandomReseeder reseeder,
            ObjectProvider<ForkListener> listeners) {
        ForkIdWatcher watcher = buildWatcher(props);
        watcher.addListener(reseeder);
        // SecureRandomReseeder implements ForkListener and is itself a bean in
        // this auto-configuration, so the ObjectProvider stream below will
        // return it alongside any user-declared ForkListener beans. Filter it
        // out to avoid registering the reseeder twice and firing every reseed
        // a second time per fork.
        listeners.orderedStream().filter(l -> l != reseeder).forEach(watcher::addListener);
        return watcher;
    }

    private static ForkIdWatcher buildWatcher(NanoVmForkHookProperties props) {
        String override = System.getProperty("nanovm.forkIdPath");
        Path path;
        if (override != null) {
            path = Path.of(override);
        } else if (props.getPath() != null && !props.getPath().isBlank()) {
            path = Path.of(props.getPath());
        } else {
            path = Path.of(ForkIdWatcher.DEFAULT_PATH);
        }
        if (props.getPollInterval() != null) {
            return ForkIdWatcher.of(path, props.getPollInterval());
        }
        return ForkIdWatcher.of(path);
    }

    /**
     * Start the watcher once the context is fully refreshed. Doing this on {@link
     * ContextRefreshedEvent} rather than from a bean {@code @PostConstruct} guarantees every {@code
     * SecureRandom} bean has been created and registered before the first poll.
     */
    @EventListener(ContextRefreshedEvent.class)
    public void startWatcher(ContextRefreshedEvent event) {
        event.getApplicationContext().getBean(ForkIdWatcher.class).start();
    }
}
