import app.nanovm.forkhook.ForkHookDoneWriter;
import app.nanovm.forkhook.ForkIdWatcher;
import app.nanovm.forkhook.SecureRandomReseeder;
import com.sun.net.httpserver.HttpServer;
import java.io.IOException;
import java.lang.management.BufferPoolMXBean;
import java.lang.management.ManagementFactory;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.SecureRandom;
import java.time.Duration;
import java.util.HexFormat;
import java.util.concurrent.atomic.AtomicInteger;

/** Synthetic read-only price table and one private counter per disposable guest. */
public final class Ledger {
    private static volatile String identity = "seed";
    private static final SecureRandom random = new SecureRandom();
    private static final AtomicInteger counter = new AtomicInteger();
    private static final int[] prices = new int[4096];

    private static long sum() {
        long result = 0;
        for (int price : prices) result += price;
        return result;
    }

    private static String measure() {
        var heap = ManagementFactory.getMemoryMXBean().getHeapMemoryUsage();
        long meta = 0, code = 0, direct = 0;
        for (var pool : ManagementFactory.getMemoryPoolMXBeans()) {
            if (pool.getName().equals("Metaspace")) meta += pool.getUsage().getUsed();
            if (pool.getName().startsWith("Code")) code += pool.getUsage().getUsed();
        }
        for (var pool : ManagementFactory.getPlatformMXBeans(BufferPoolMXBean.class)) {
            if (pool.getName().equals("direct")) direct += pool.getMemoryUsed();
        }
        byte[] nonce = new byte[16];
        random.nextBytes(nonce);
        var compiler = ManagementFactory.getCompilationMXBean();
        long jit = compiler != null && compiler.isCompilationTimeMonitoringSupported()
                ? compiler.getTotalCompilationTime() : -1;
        return String.format(java.util.Locale.ROOT,
                "{\"id\":\"%s\",\"nonce\":\"%s\",\"n\":%d,\"sum\":%d,\"heap\":%d,"
                + "\"committed\":%d,\"meta\":%d,\"code\":%d,\"direct\":%d,\"jit_ms\":%d,"
                + "\"classes\":%d,\"threads\":%d,\"uptime_ms\":%d}",
                identity, HexFormat.of().formatHex(nonce), counter.incrementAndGet(), sum(),
                heap.getUsed(), heap.getCommitted(), meta, code, direct, jit,
                ManagementFactory.getClassLoadingMXBean().getLoadedClassCount(),
                ManagementFactory.getThreadMXBean().getThreadCount(),
                ManagementFactory.getRuntimeMXBean().getUptime());
    }

    public static void main(String[] args) throws IOException {
        for (int i = 0; i < prices.length; i++) prices[i] = (i * 17) % 101;
        boolean nativeRun = args.length == 1 && args[0].equals("native");
        if (!nativeRun) {
            boolean shortPoll = args.length == 1 && args[0].equals("poll-10ms");
            if (args.length != 0 && !shortPoll) throw new IllegalArgumentException("unknown profile");
            var watcher = shortPoll
                    ? ForkIdWatcher.of(Path.of(ForkIdWatcher.DEFAULT_PATH), Duration.ofMillis(10))
                    : ForkIdWatcher.ofDefault();
            watcher.addListener(new SecureRandomReseeder().register(random));
            watcher.addListener(event -> {
                String id = event.forkId();
                if (!id.matches("[a-zA-Z0-9_-]{1,128}")) throw new IllegalStateException();
                try {
                    Files.writeString(Path.of("/tmp/worker"), id);
                } catch (IOException error) {
                    throw new IllegalStateException(error);
                }
                identity = id;
            });
            watcher.addListener(new ForkHookDoneWriter(Path.of("/run/nanovm/java/ack")));
            watcher.startIncludingCurrent();
        }
        var server = HttpServer.create(new InetSocketAddress(
                nativeRun ? "127.0.0.1" : "169.254.0.2", nativeRun ? 0 : 8080), 4);
        server.createContext("/", exchange -> {
            try (exchange) {
                byte[] result = measure().getBytes(StandardCharsets.UTF_8);
                exchange.getResponseHeaders().set("Connection", "close");
                exchange.sendResponseHeaders(200, result.length);
                exchange.getResponseBody().write(result);
            }
        });
        server.start();
        if (nativeRun) System.out.println(server.getAddress().getPort());
    }
}
