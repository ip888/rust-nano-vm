import Link from "next/link";
import QuickStart from "./components/QuickStart";
import GitHubStats from "./components/GitHubStats";
import styles from "./home.module.css";

export const revalidate = 300;

const repo = "https://github.com/ip888/rust-nano-vm";
const file = repo + "/blob/main/";
const tested = "3e0748b45bbc833377da9fe3b513208aafc85334";
const release = repo + "/releases/tag/v0.0.4-rc2";
const local = file + "docs/local.md";
const install = `(
  set -eu
  umask 077
  cd "$(mktemp -d "$HOME/nanovm.XXXXXXXX")"
  pkg=rust-nano-vm-0.0.4-rc2-x86_64-unknown-linux-gnu
  url=https://github.com/ip888/rust-nano-vm/releases/download/v0.0.4-rc2
  curl --proto '=https' --proto-redir '=https' -fLsS "$url/$pkg.tar.gz" -o bundle.tar.gz
  echo '4beddae9f9b4b9a737b038d5d4bcd77534baca3b2d778575753bbafc7c65d7b6  bundle.tar.gz' | sha256sum -c -
  tar xzf bundle.tar.gz
  cd "$pkg"
  pwd
  sha256sum --quiet --strict -c SHA256SUMS
  ./nanovm local doctor
  ./nanovm local setup
  ./nanovm local run
)`;
const catalogue = file + "tools/demo/README.md";
const quickstart = file + "docs/static-quickstart.md";
const report = repo + "/blob/f8ecc2de832d080702c1d9cec70d5063d588d611/docs/static-intel-2026-12-30.md";
const mixedReport = repo + "/blob/0fd33b56d8fa9e7b29269d80d4e7f0ad9bad464d/docs/mixed-intel-2026-12-30/README.md";
const batchGuide = repo + "/blob/d36e9192ae53418a59533cdcea0b3a76f9201ccc/docs/mixed-workloads.md";
const invoiceGuide = repo + "/blob/fe6b1a7d38904e1fd4a95d948354be752022991b/docs/invoice-stages.md";
const guests = [
  ["Go HTTP", "20.130", "78.088", "94.198"],
  ["Rust worker", "19.816", "65.634", "132.078"],
];

function Snapshot() {
  return (
    <figure className={styles.diagram}>
      <figcaption>One warm snapshot <span>Three sequential forks</span></figcaption>
      <div className={styles.source}>Fixture loaded <span>Counter = 0</span></div>
      <svg viewBox="0 0 300 60" aria-hidden="true" preserveAspectRatio="none">
        <path d="M150 0V60 M48 60V40Q48 30 58 30H242Q252 30 252 40V60"
          stroke="currentColor" fill="none" strokeWidth="1.5" />
        <circle cx="150" cy="30" r="4" fill="currentColor" />
      </svg>
      <div className={styles.copies}>
        {[1, 2, 3].map(i => (
          <div key={i}><span>VM 0{i}</span>1 → 2</div>
        ))}
      </div>
      <p>Each guest inherits the fixture, gets a fresh identity and increments its own counter twice.</p>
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
          <a href="#quick-start">Quick Start</a>
          <a href="#results">Results</a>
          <a href={file + "README.md"}>README</a>
          <a href={repo}>GitHub ↗</a>
        </nav>
      </header>
      <main id="main-content">
        <section className={styles.hero}>
          <div>
            <p className={styles.label}>Our vision · Developer preview</p>
            <h1>Universal Workload <span>Acceleration</span></h1>
            <p>Start an application once. Save its ready state and give each test
              or batch job a fresh Linux microVM on your own hardware.</p>
            <p>Teams can reuse startup work while keeping each job’s changes
              separate. NanoVM is an independent, open-source Rust runtime
              built on Linux KVM.</p>
            <div className={styles.actions}>
              <a href="#quick-start">Run the sample →</a>
              <a href="#results">See the measurements</a>
            </div>
          </div>
          <Snapshot />
        </section>

        <section id="quick-start" aria-labelledby="start">
          <p className={styles.label}>Linux x86-64 / Developer preview</p>
          <h2 id="start">Run your first isolated job</h2>
          <p>Use the <a href={release}>v0.0.4-rc2 download</a> to try the included
            Rust worker. No checkout, compilation or Docker required.</p>
          <p>Use a regular account on a <a href={file + "docs/kvm-host.md"}>Linux KVM host</a> with
            access to <code>/dev/kvm</code>, glibc 2.34+, libgcc, Bash, curl, tar, sha256sum
            and Python 3.11+ with lzma. Allow 2 GiB each of free RAM and disk.</p>
          <p>The commands verify the archive before extraction. Setup fetches
            a checksum-verified Debian BusyBox package for the guest.</p>
          <QuickStart commands={install} />
          <p><strong>What to look for</strong> · A fresh fork ID, <code>&quot;counter&quot;: 1</code> and
            a final <code>&quot;cleaned&quot;: true</code> with exit code 0. The guest and snapshot
            are gone. The printed directory holds the reusable bundle.</p>
          <nav aria-label="Local session guides">
            <a href={local + "#reuse-a-snapshot"}>Run more workers</a>
            <a href={local + "#troubleshooting"}>Troubleshooting</a>
            <a href={file + "docs/local-intel.md"}>Release test results</a>
          </nav>
        </section>
        <section aria-labelledby="adapt">
          <p className={styles.label}>Compatibility / Advanced guides</p>
          <h2 id="adapt">Bring your own workload</h2>
          <p>In the extracted directory, try <code>./nanovm local run --binary ./my-server</code> for
            a trusted static Linux amd64 <code>ET_EXEC</code> server with a safe
            HTTP readiness check on port 8080. Keep secrets, live connections
            and unfinished work out of snapshots.</p>
          <p>See the <a href={local + "#bring-a-trusted-application"}>application contract</a> or
            follow the <a href={quickstart}>advanced source build</a> for the separate examples below.</p>
          <div className={styles.columns}>
            <article>
              <h3>Go and Rust</h3>
              <p>Verify three sequential forks per example. Check HTTP responses
                in Go or a fresh fork acknowledgment and file outputs in Rust.</p>
              <a href={quickstart + "#supply-your-own-executable"}>Static binary guide ↗</a>
            </article>
            <article>
              <h3>Python and Node.js</h3>
              <p>Package a trusted catalogue image, fork twice and check distinct
                guest identities and independent counters.</p>
              <nav aria-label="Catalogue examples">
                <a href={catalogue + "#run-from-the-repository-root"}>Python</a>
                <a href={catalogue + "#node-22-reference"}>Node.js 22</a>
              </nav>
            </article>
            <article>
              <h3>Java integration tests</h3>
              <p>Warm Spring Petclinic on JDK 21. Verify fork hooks, HTTP readiness
                and independent H2 writes.</p>
              <nav aria-label="Java examples">
                <a href={file + "docs/java-cold-start-quickstart.md"}>Petclinic</a>
                <a href={file + "tools/demo/junit.md"}>JUnit 5</a>
              </nav>
            </article>
          </div>
          <p><strong>Compatibility.</strong> The language-neutral interface still requires
            a compatible guest and an application that can safely resume. Reconnect
            external services and refresh identity before accepting work.
            See the <a href={file + "docs/workload-boundaries.md"}>compatibility matrix</a>.</p>
          <p><a href={file + "docs/workload-roadmap.md"}>Workload roadmap</a> · Local OCI packaging is experimental.
            Dynamic executables, general OCI images, ARM64, NanoVM Remote,
            a web console and AI orchestration are planned research.</p>
        </section>

        <section id="results" aria-labelledby="mixed">
          <p className={styles.label}>Intel KVM / Mixed workloads</p>
          <h2 id="mixed">50 jobs from four snapshots</h2>
          <p>One Intel Core i5-5250U laptop ran <strong>one guest at a time</strong>.
            Each job got a fresh fork. We checked 20 Go quotes, 20 Rust document
            totals, five Python lookups and five Node.js lookups.</p>
          <table>
            <caption>Same 50 inputs · seconds per batch</caption>
            <thead><tr><th scope="col">Method</th><th scope="col">Setup</th><th scope="col">Total</th></tr></thead>
            <tbody>
              <tr><th scope="row">50 forks</th><td>25.619</td><td>33.322</td></tr>
              <tr><th scope="row">50 fresh boots</th><td>7.013</td><td>117.792</td></tr>
            </tbody>
          </table>
          <p>One run per method. Totals include server setup, execution and cleanup.
            Fork setup includes warming and snapshotting each application.
            Both totals exclude builds, packaging and local input preparation.
            In separate Go and Rust trials, native processes finished fastest
            and shared the host kernel.</p>
          <h3>Testing an agent workflow</h3>
          <p>Six synthetic invoices took seven forks, including one correction.
            A deterministic parser stood in for the model. The host verified the
            amounts and recorded each invoice once in SQLite. No live inference
            or email was involved.</p>
          <nav aria-label="Mixed workload sources">
            <a href={mixedReport}>Intel report and raw timings ↗</a>
            <a href={batchGuide}>Run the mixed queue</a>
            <a href={invoiceGuide}>Try the invoice stages</a>
          </nav>
        </section>

        <section aria-labelledby="measurements">
          <p className={styles.label}>Intel KVM / 30 December 2026</p>
          <h2 id="measurements">When can a fork do useful work?</h2>
          <p>One run per example on an Intel Core i5-5250U with 7,835 MiB RAM.
            Each run restored three guests in sequence. Here is the first guest of each run.</p>
          <table>
            <caption>First fork · milliseconds</caption>
            <thead><tr><th scope="col">Guest</th><th scope="col">Restore</th><th scope="col">Ready</th><th scope="col">First result</th></tr></thead>
            <tbody>{guests.map(([name, ...times]) => (
              <tr key={name}>
                <th scope="row">{name}</th>
                {times.map((time, i) => <td key={i}>{time}</td>)}
              </tr>
            ))}</tbody>
          </table>
          <p>Restore measures the internal worker only. Ready and first result
            both start at the fork request. Readiness requires an HTTP 200 for Go
            or a fresh acknowledgment for Rust. First result includes a separate
            operation. These times overlap.</p>
          <p>Preparing the parent and snapshot took extra time. In separate paired
            tests including setup and cleanup, fresh boot won at one case and
            snapshot reuse won at three for both examples. We did not test two.
            Native processes started fastest for these tiny fixtures and share the host kernel.</p>
          <p className={styles.commit}>Tested commit <a href={repo + "/commit/" + tested}>{tested}</a></p>
          <nav aria-label="Measurement sources">
            <a href={report}>Go and Rust measurements</a>
            <a href={file + "docs/intel-kvm-acceptance-2026-12-29.md"}>Java, Python and Node.js evidence</a>
            <a href={file + "BENCHMARKS.md"}>Benchmark methodology</a>
          </nav>
        </section>

        <section>
          <h2>Share your workload</h2>
          <p>Help adapt NanoVM to your build, test or batch job. Share a reproducible,
            non-sensitive example and the readiness check you use. We welcome
            open-source contributions and integration ideas.</p>
          <nav aria-label="Collaboration">
            <a href={repo + "/issues"}>Discuss on GitHub ↗</a>
            <a href={file + "docs/openapi.json"}>Explore the API</a>
            <Link href="/assessment">JVM feasibility assessment</Link>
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
