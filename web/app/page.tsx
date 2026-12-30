import Link from "next/link";
import GitHubStats from "./components/GitHubStats";
import styles from "./home.module.css";

export const revalidate = 300;

const repo = "https://github.com/ip888/rust-nano-vm";
const file = repo + "/blob/main/";
const tested = "f0bdf7aacc8ab103d5966285e988658472c5d613";
const catalogue = file + "tools/demo/README.md";
const guests = [
  ["Spring Petclinic", "Java 21 · Release", "4.661877", "0.490066", "0.113473"],
  ["Python catalogue", "Debug", "0.327851", "0.049683", null],
  ["Node.js catalogue", "Debug", "0.232528", "0.099487", null],
];

function Snapshot() {
  return (
    <figure className={styles.diagram}>
      <figcaption>Spring Petclinic <span>H2 state</span></figcaption>
      <div className={styles.source}>NanoSeed <span>Warm snapshot</span></div>
      <svg viewBox="0 0 300 60" aria-hidden="true" preserveAspectRatio="none">
        <path d="M150 0V60 M48 60V40Q48 30 58 30H242Q252 30 252 40V60"
          stroke="currentColor" fill="none" strokeWidth="1.5" />
        <circle cx="150" cy="30" r="4" fill="currentColor" />
      </svg>
      <div className={styles.copies}>
        {[1, 2, 3].map(i => (
          <div key={i}><span>VM 0{i}</span>NanoFork{i}</div>
        ))}
      </div>
      <p>All three copies inherited the same city. Each kept its own edit.</p>
    </figure>
  );
}

export default function Home() {
  return (
    <div className={styles.home}>
      <a href="#main-content" className="sr-only focus:not-sr-only">Skip to content</a>
      <header>
        <Link href="/" className={styles.brand}>nano<span>vm</span></Link>
        <nav aria-label="Main">
          <a href="#results">Results</a>
          <a href={file + "README.md"}>README</a>
          <a href={repo}>GitHub ↗</a>
        </nav>
      </header>
      <main id="main-content">
        <section className={styles.hero}>
          <div>
            <p className={styles.label}>Rust + KVM / Developer preview</p>
            <h1>Warm up once.<br /><span>Test in isolation.</span></h1>
            <p>NanoVM is an open-source, language-independent application snapshot and execution runtime.
              Start your app in a Linux microVM, capture its warmed state and restore
              a fresh copy for each test on your own CI runner.</p>
            <div className={styles.actions}>
              <a href={file + "docs/java-cold-start-quickstart.md"}>Java quickstart →</a>
              <a href={catalogue}>Python &amp; Node.js</a>
            </div>
          </div>
          <Snapshot />
        </section>

        <section aria-labelledby="start">
          <p className={styles.label}>Getting started</p>
          <h2 id="start">Choose a workload</h2>
          <p>Use a <a href={file + "docs/kvm-host.md"}>Linux x86-64 host</a> with
            Intel VT-x or AMD-V and read/write access to <code>/dev/kvm</code>.
            Allow space for the snapshot and RAM for every live guest. Mock tests skip guest boot.</p>
          <div className={styles.columns}>
            <article>
              <h3>Java integration tests</h3>
              <p>Warm Spring Petclinic on JDK 21. Check each fork acknowledgment,
                readiness and HTTP response before testing independent H2 writes.</p>
              <a href={file + "tools/demo/junit.md"}>Run JUnit on KVM ↗</a>
            </article>
            <article>
              <h3>Python &amp; Node.js services</h3>
              <p>Build the Python or <a href={catalogue + "#node-22-reference"}>Node.js 22</a> catalogue.
                Fork twice via the REST API and verify distinct identities, counters and cleanup.</p>
              <a href={catalogue + "#check-snapshot-deletion-and-guest-file-isolation"}>Test recovery and isolation ↗</a>
            </article>
            <article>
              <h3>Self-hosted CI</h3>
              <p>Share the initial setup across a test suite. Compare total job time
                including warmup, snapshot, restores and teardown with your existing setup.</p>
              <nav aria-label="Client libraries">
                <a href={file + "docs/openapi.json"}>API</a>
                {["Java", "Python", "TypeScript"].map(name =>
                  <a key={name} href={file + "clients/" + name.toLowerCase() + "/README.md"}>{name}</a>)}
              </nav>
            </article>
          </div>
          <p><strong>Have a static Linux amd64 binary?</strong>{" "}
            <a href={file + "docs/static-quickstart.md"}>Try the Go service or Rust worker</a>{" "}
            without Docker. Both examples load a fixture once and check independent
            outputs across three sequential restores. See the{" "}
            <a href={file + "docs/workload-boundaries.md"}>compatibility matrix</a> for limits.</p>
          <p><strong>Verified on KVM.</strong> One JUnit 5 test used the Java SDK and
            Testcontainers driver to check two Python guests with independent counters.
            A separate recovery test confirmed a prewarmed copy kept the original
            temporary file after snapshot deletion. This covers volatile guest storage only.</p>
          <p><strong>Experimental OCI support.</strong> Package trusted local images as
            verified version 2 initramfs templates. Pin both kernel and archive hashes.
            Arbitrary images and disk-backed root filesystems are outside this KVM path.
            Copy-on-write memory isolates guest writes. External databases, credentials
            and network connections need application-specific handling.</p>
        </section>

        <section id="results" aria-labelledby="measurements">
          <p className={styles.label}>Intel KVM / 29 December 2026</p>
          <h2 id="measurements">What the restore timer measured</h2>
          <p>One successful run per workload on a Core i5-5250U with 2 cores,
            4 threads and 7,835 MiB RAM. These worker spans exclude HTTP probes.
            Build profiles and workloads differ. Each column is one observation in order.</p>
          <table>
            <caption>Worker restore duration in seconds</caption>
            <thead><tr><th scope="col">Guest</th><th scope="col">First</th><th scope="col">Second</th><th scope="col">Third</th></tr></thead>
            <tbody>{guests.map(([name, build, ...times]) => (
              <tr key={name}>
                <th scope="row">{name}<span>{build}</span></th>
                {times.map((time, i) => <td key={i}>{time ?? <span aria-label="No third copy">—</span>}</td>)}
              </tr>
            ))}</tbody>
          </table>
          <p className={styles.commit}>Tested commit <a href={repo + "/commit/" + tested}>{tested}</a></p>
          <h3>When did Petclinic answer?</h3>
          <p>All times below are cumulative seconds from control-plane launch.
            Parent readiness arrived at 66.327 s and the first HTTP 200 at 66.348 s.
            The snapshot API returned 201 at 85.264 s. No separate snapshot duration was recorded.</p>
          <p>Child readiness arrived at 90.236, 92.110 and 92.705 s.
            Their first HTTP 200 responses arrived at 91.206, 92.354 and 92.790 s.
            Three distinct hook acknowledgments matched the children.
            Cleanup removed all four VMs and the snapshot.</p>
          <h3>What failed before the successful retry?</h3>
          <p>The debug server missed its 10-second startup deadline. Memory pressure
            stopped the first release run after one restore. The same release artifacts
            passed after closing applications. Child clocks lagged by 20, 26 and 26 seconds
            before client correction. Correct time at the first resumed instruction remains unverified.</p>
          <p>These samples cannot establish percentiles, a general speedup or production readiness.
            The earlier Intel acceptance run used a different revision and timing method.</p>
          <nav aria-label="Measurement sources">
            <a href={file + "docs/intel-kvm-acceptance-2026-12-29.md"}>December 29 acceptance record</a>
            <a href={file + "BENCHMARKS.md"}>Benchmark methodology</a>
            <a href={file + "docs/intel-kvm-acceptance.md"}>Earlier Intel acceptance</a>
            <a href={file + "tools/demo/petclinic.py"}>Petclinic recorder</a>
          </nav>
        </section>

        <section>
          <h2>Evaluate your JVM workload</h2>
          <p>A paid feasibility assessment covers one application, its startup costs
            and the constraints on safe reuse in your environment.</p>
          <nav aria-label="Assessment">
            <Link href="/assessment">Scope and prerequisites</Link>
            <a href="/jvm-cold-start-feasibility-assessment.txt" download>Download the brief</a>
          </nav>
        </section>
        <section>
          <h2>Project activity</h2>
          <GitHubStats owner="ip888" repo="rust-nano-vm" fallbackStars={0} fallbackForks={0} />
        </section>
      </main>
      <footer>
        <nav aria-label="Project">
          <a href={repo}>GitHub</a>
          <a href={file + "README.md#roadmap"}>Roadmap</a>
          <a href={file + "docs-site/content/security.md"}>Security</a>
          <a href={file + "LICENSE-APACHE"}>Apache-2.0</a> or <a href={file + "LICENSE-MIT"}>MIT</a>
        </nav>
      </footer>
    </div>
  );
}
