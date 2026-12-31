/* SPDX-License-Identifier: Apache-2.0 OR MIT */
package app.nanovm.forkhook.springboot;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import app.nanovm.forkhook.ForkEvent;
import app.nanovm.forkhook.ForkHookDoneWriter;
import app.nanovm.forkhook.ForkIdWatcher;
import app.nanovm.forkhook.ForkListener;
import app.nanovm.forkhook.SecureRandomReseeder;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.SecureRandom;
import java.util.UUID;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;
import org.springframework.boot.autoconfigure.AutoConfigurations;
import org.springframework.boot.test.context.runner.ApplicationContextRunner;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;

class NanoVmForkHookAutoConfigurationTest {

    private final ApplicationContextRunner runner =
            new ApplicationContextRunner()
                    .withConfiguration(
                            AutoConfigurations.of(NanoVmForkHookAutoConfiguration.class));

    @Test
    void wiresWatcherReseederAndRegistersSecureRandomBeans(@TempDir Path tmp) throws Exception {
        Path forkId = tmp.resolve("fork_id");
        runner.withPropertyValues(
                        "nanovm.fork-hook.path=" + forkId.toAbsolutePath(),
                        "nanovm.fork-hook.fork-hook-done-path=" + tmp.resolve("fork_hook_done"),
                        "nanovm.fork-hook.poll-interval=20ms")
                .withUserConfiguration(AppRngConfig.class)
                .run(
                        ctx -> {
                            assertNotNull(ctx.getBean(ForkIdWatcher.class));
                            SecureRandomReseeder reseeder = ctx.getBean(SecureRandomReseeder.class);
                            assertEquals(1, reseeder.registered());
                            TestListener listener = ctx.getBean(TestListener.class);
                            Files.writeString(forkId, UUID.randomUUID().toString());
                            assertTrue(listener.latch.await(2, TimeUnit.SECONDS));
                            assertNotNull(listener.lastEvent);
                            assertNotNull(listener.lastEvent.forkId());
                            // The reseeder is itself a ForkListener bean; make
                            // sure the starter did not register it twice (it
                            // would fire two reseeds per fork otherwise).
                            Thread.sleep(80);
                            assertEquals(
                                    1,
                                    listener.fireCount.get(),
                                    "user ForkListener should fire exactly once per fork");
                        });
    }

    @Test
    void forkHookDoneWriterFiresAfterReseeder(@TempDir Path tmp) throws Exception {
        Path forkId = tmp.resolve("fork_id");
        Path ack = tmp.resolve("fork_hook_done");
        runner.withPropertyValues(
                        "nanovm.fork-hook.path=" + forkId.toAbsolutePath(),
                        "nanovm.fork-hook.fork-hook-done-path=" + ack.toAbsolutePath(),
                        "nanovm.fork-hook.poll-interval=20ms")
                .withUserConfiguration(AppRngConfig.class)
                .run(
                        ctx -> {
                            ForkHookDoneWriter writer = ctx.getBean(ForkHookDoneWriter.class);
                            assertEquals(ack.toAbsolutePath(), writer.path().toAbsolutePath());
                            TestListener listener = ctx.getBean(TestListener.class);
                            String newId = UUID.randomUUID().toString();
                            Files.writeString(forkId, newId);
                            assertTrue(listener.latch.await(2, TimeUnit.SECONDS));
                            // User listener fired -> writer must have fired too (it is
                            // registered after it), and its ack content equals fork_id.
                            long deadline = System.nanoTime() + 2_000_000_000L;
                            while (System.nanoTime() < deadline && !Files.isRegularFile(ack)) {
                                Thread.sleep(20);
                            }
                            assertTrue(Files.isRegularFile(ack), "writer must produce the ack");
                            assertEquals(newId, Files.readString(ack).trim());
                        });
    }

    @Test
    void forkHookDoneWriterRemovesStaleAckAtStartup(@TempDir Path tmp) throws Exception {
        Path forkId = tmp.resolve("fork_id");
        Path ack = tmp.resolve("fork_hook_done");
        Files.writeString(ack, "parent-snapshot-id");
        runner.withPropertyValues(
                        "nanovm.fork-hook.path=" + forkId.toAbsolutePath(),
                        "nanovm.fork-hook.fork-hook-done-path=" + ack.toAbsolutePath())
                .run(
                        ctx -> {
                            // Bean creation runs removeStaleAck(); the file should be gone
                            // until the next fork fires the writer.
                            ctx.getBean(ForkHookDoneWriter.class);
                            assertEquals(false, Files.exists(ack));
                        });
    }

    @Test
    void acknowledgesForkPublishedBeforeContextRefresh(@TempDir Path tmp) throws Exception {
        Path forkId = tmp.resolve("fork_id");
        Path ack = tmp.resolve("fork_hook_done");
        String id = UUID.randomUUID().toString();
        Files.writeString(forkId, id + "\n");
        Files.writeString(ack, "old-snapshot-id");
        runner.withPropertyValues(
                        "nanovm.fork-hook.path=" + forkId,
                        "nanovm.fork-hook.fork-hook-done-path=" + ack)
                .withUserConfiguration(AppRngConfig.class)
                .run(
                        ctx -> {
                            TestListener listener = ctx.getBean(TestListener.class);
                            assertTrue(
                                    listener.latch.await(2, TimeUnit.SECONDS), "missing cold fork");
                            assertEquals(id, listener.lastEvent.forkId());
                            long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(2);
                            while (System.nanoTime() < deadline && !Files.isRegularFile(ack)) {
                                Thread.sleep(10);
                            }
                            assertEquals(id, Files.readString(ack).trim());
                            assertEquals(1, listener.fireCount.get());
                        });
    }

    @Test
    void disabledPropertyPreventsWiring() {
        runner.withPropertyValues("nanovm.fork-hook.enabled=false")
                .run(
                        ctx -> {
                            assertEquals(0, ctx.getBeansOfType(ForkIdWatcher.class).size());
                            assertEquals(0, ctx.getBeansOfType(SecureRandomReseeder.class).size());
                        });
    }

    @Test
    void autoRegisterCanBeTurnedOff(@TempDir Path tmp) throws Exception {
        Path forkId = tmp.resolve("fork_id");
        runner.withPropertyValues(
                        "nanovm.fork-hook.path=" + forkId.toAbsolutePath(),
                        "nanovm.fork-hook.fork-hook-done-path=" + tmp.resolve("fork_hook_done"),
                        "nanovm.fork-hook.auto-register-secure-random-beans=false")
                .withUserConfiguration(AppRngConfig.class)
                .run(
                        ctx -> {
                            SecureRandomReseeder reseeder = ctx.getBean(SecureRandomReseeder.class);
                            assertEquals(0, reseeder.registered());
                        });
    }

    @Configuration
    static class AppRngConfig {
        @Bean
        SecureRandom appRandom() {
            return new SecureRandom();
        }

        @Bean
        TestListener testListener() {
            return new TestListener();
        }
    }

    static final class TestListener implements ForkListener {
        final CountDownLatch latch = new CountDownLatch(1);
        final AtomicInteger fireCount = new AtomicInteger();
        volatile ForkEvent lastEvent;

        @Override
        public void onFork(ForkEvent event) {
            lastEvent = event;
            fireCount.incrementAndGet();
            latch.countDown();
        }
    }
}
