# Sizing a JVM snapshot

Start with the existing bytecode application. Keep the runtime, input,
heap, guest size and isolation fixed while changing one variable at a
time. Measure the cold launch and an ordinary local JVM alongside capture,
first fork, later forks and verified application results. Run the
[small fixture](README.md) before considering a larger test.

## What consumes memory

- The measured 21.0.5 fixture uses `-Xms16m -Xmx64m`. These limit the heap.
  At width four, the ordinary control parent reported a median 1995280
  bytes used and 16252928 committed after its third request. Metaspace
  used 10816200 bytes, code pools 2097280 bytes and direct buffers 8192
  bytes. Heap used includes objects awaiting collection. The post-GC live
  set and total native allocations remain unknown.
- The control reported 1519 loaded classes and 179 ms cumulative compiler
  time. Compiler work can overlap application execution. Class counts,
  uptime, JIT time and the two additional requests do not isolate class
  loading, safepoints or prove steady-state throughput. The service itself
  queries management beans. This instrumentation changes warm-up.
- Guest Linux also needs RAM for the kernel, unpacked files, cache, native
  libraries, stacks, buffers and work after fork. Look at guest
  MemAvailable, Cached and AnonPages alongside host PSS, swap, faults and
  pressure. Never set the VM limit equal to the heap maximum. Keep the
  full configured guest charge plus overhead even when a warm sample
  shares many pages.
- With the same linked runtime on this **host**, `java -Xms16m -Xmx64m
  -XX:+PrintFlagsFinal -version` reported G1, tiered compilation,
  UseContainerSupport and ThreadStackSize 1024 KiB. This does not identify
  the guest collector or resident stack bytes. Record the actual guest
  ergonomics with `-XshowSettings:system -XX:+PrintCommandLineFlags` in
  a separate profile. A guest sees its own CPU and memory topology.
  Check the [JDK 21 launcher](https://docs.oracle.com/en/java/javase/21/docs/specs/man/java.html)
  and [collector guide](https://docs.oracle.com/en/java/javase/21/gctuning/available-collectors.html).
- Profile suspected pauses in a separate run with
  `-Xlog:gc*,safepoint,class+load=info`. With a full diagnostic JDK try
  `-XX:NativeMemoryTracking=summary` and `jcmd PID VM.native_memory summary`.
  [NMT](https://docs.oracle.com/en/java/javase/21/vm/native-memory-tracking.html)
  has overhead and incomplete coverage. Keep diagnostic output private.
  Do not force a collection at capture, guess a collector or reduce stack
  limits without testing the actual workload.

## Choose an image

[Linking modules](https://docs.oracle.com/en/java/javase/21/docs/specs/man/jlink.html)
requires an accurate module list including reflection, plugins, locales,
TLS and drivers. This fixture's three modules are insufficient for many
applications. Its optional compression flag uses the JDK 21 documented
level 2 spelling. The tested build warns it is deprecated. Pin the
toolchain to reproduce this experiment. When moving to another JDK,
review its supported flags and repeat the measurements. Keep a full
supported JRE when the required modules are unknown.

The linked image contained no default classes.jsa. Evaluate
[CDS or AppCDS](https://docs.oracle.com/en/java/javase/21/vm/class-data-sharing.html)
as a separate cold-start experiment with a fixed JDK, class path and
training input. A class archive is different from host sharing of a
private snapshot mapping. Measure both guest cache growth and page faults
before changing the restore path. [CRaC](https://docs.azul.com/crac/index.html)
requires a compatible runtime and resource lifecycle work.
[Native Image](https://www.graalvm.org/jdk21/reference-manual/native-image/)
uses ahead-of-time builds and can need reachability metadata. Neither
was used or measured.

## Before a heavier acceptance run

The [pressure stop](../petclinic-pressure.md) remains in effect.
A prior successful Petclinic trial on a different stack cannot substitute
for testing this runtime. The first failed heavy capture on a constrained
host is a reason to stop. Do not shrink its heap or dataset simply to
pass the guard. Use the following procedure on an approved host with additional headroom.

1. Pin the application JAR, JDK, image, kernel, agent, production worker,
   jailer and control plane. Use the same H2 fixture, profiles and endpoints.
   Confirm the host, disk, cgroup and pressure gates with an independent
   supervisor. Run the recorder command in the linked pressure report with
   fresh paths for each candidate. Record cold readiness, first HTTP, seed,
   capture, first and subsequent restores, acknowledgment and cleanup.
2. Keep secrets, tenant state, open database connections, sessions and
   outbound jobs out of the golden image. Seed only the synthetic H2 state.
   Install the watcher before readiness and process an already present
   fork ID. On each fork reseed registered generators, create private
   scratch space and reestablish required resources before acknowledging
   the current ID. A failed listener or stale ack must block dispatch.
   Validate a new client connection, mutate one owner's record on one
   sibling and verify the other siblings retain their own seeded state.
3. Establish a baseline at the unchanged 2048 MiB. Use guest memory and
   native profiles to size a proposed smaller configuration under the
   same representative workload. Verify headroom during JIT, peak requests,
   idle recovery and repeated fork cycles. Reject any correctness change,
   unexplained retry, pressure stop, missing ack, loss of isolation or
   residual VM, socket, snapshot or worker. Compare the entire path.
   No smaller Petclinic configuration has passed this gate.

## Additional fixture comparisons

Build separate fresh directories with the same pinned inputs. Leave
the fourth argument empty for the ordinary control. Choose at most
one optional fourth argument to `tools/demo/apps/jvm/build.sh`.

- `--cds` creates a base class archive with the linked JVM. The fixture
  requires `-Xshare:on` so a failed mapping cannot silently fall back.
  The JDK class list can include classes absent from this small module
  set. Check the dump warnings and confirm actual guest startup.
- `--poll-10ms` changes only this fixture's fork-ID polling interval
  from 50 to 10 ms. The watcher still handles an existing ID, runs the
  reseed and private-file listeners, then writes the acknowledgment.
  More frequent wakeups can cost CPU in long-lived guests.

Compare cold HTTP, hook time, first correct response, CPU and residency
separately. Neither option changes the SDK or application defaults.
