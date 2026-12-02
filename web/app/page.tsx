import GitHubStats from "./components/GitHubStats";
import Link from "next/link";

export const revalidate = 300;

export default function Home() {
  return (
    <>
      <a
        href="#main-content"
        className="sr-only z-50 rounded bg-[var(--color-fg)] px-4 py-2 text-[var(--color-bg)] focus:not-sr-only focus:fixed focus:left-4 focus:top-4"
      >
        Skip to content
      </a>
      <main
        id="main-content"
        className="mx-auto min-h-screen max-w-4xl px-6 py-16 md:py-24"
      >
        <header className="mb-16 md:mb-24">
          <div className="mb-4 inline-flex items-center gap-2 rounded-full border border-[var(--color-border)] bg-[var(--color-bg-elev)] px-3 py-1 text-xs font-medium text-[var(--color-fg-dim)]">
            <span
              className="h-1.5 w-1.5 rounded-full bg-[var(--color-accent)]"
              aria-hidden="true"
            />
            Linux x86_64 + KVM
          </div>
          <h1 className="mb-6 text-5xl font-semibold leading-[1.05] tracking-tight md:text-6xl lg:text-7xl">
            Sub-second JVM cold-start
            <br />
            <span className="text-[var(--color-fg-dim)]">
              feasibility for enterprise Java.
            </span>
          </h1>
          <p className="max-w-2xl text-lg leading-relaxed text-[var(--color-fg-dim)] md:text-xl">
            KVM microVM snapshot/restore plus MAP_PRIVATE fork-many. Our
            reproducible Spring Petclinic prototype restored a warmed Spring
            Boot workload in{" "}
            <span className="text-[var(--color-fg)]">3.37 ms p50</span>.
            Assess whether the same approach fits your application and
            operating environment.
          </p>
          <div className="mt-8 flex flex-wrap gap-3">
            <Link
              href="/assessment"
              className="rounded-md bg-[var(--color-accent)] px-5 py-3 font-medium text-black transition hover:bg-[#6aaaff] focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-[var(--color-accent)]"
            >
              View the paid assessment
            </Link>
            <a
              href="https://github.com/ip888/rust-nano-vm/blob/main/BENCHMARKS.md"
              className="rounded-md border border-[var(--color-border)] px-5 py-3 font-medium transition hover:border-[var(--color-fg-faint)] focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-[var(--color-accent)]"
            >
              Read benchmark methodology
            </a>
          </div>
        </header>

        <section
          aria-labelledby="prototype-results"
          className="mb-16 grid grid-cols-1 gap-8 md:grid-cols-3"
        >
          <h2 id="prototype-results" className="sr-only">
            Snapshot and fork prototype results
          </h2>
          <Metric
            label="Warm restore, p50"
            value="3.37 ms"
            detail="Spring Petclinic, 20 forks, one host"
          />
          <Metric
            label="Parallel restore"
            value="< 1 s"
            detail="50 tinyconfig guests, one prototype run"
          />
          <Metric
            label="Incremental RSS per fork"
            value="172 KiB"
            detail="Tinyconfig guest, fresh host, prototype run"
          />
        </section>

        <section className="mb-16" aria-labelledby="assessment-heading">
          <div className="rounded-lg border border-[var(--color-border)] bg-[var(--color-bg-elev)] p-7 md:p-8">
            <p className="mb-3 text-xs font-medium uppercase tracking-wider text-[var(--color-accent)]">
              Paid, scoped engagement
            </p>
            <h2
              id="assessment-heading"
              className="mb-4 text-3xl font-semibold tracking-tight"
            >
              JVM Cold-Start Feasibility Assessment
            </h2>
            <p className="mb-6 max-w-2xl text-[var(--color-fg-dim)]">
              A technical assessment to test one representative Java workload,
              quantify cold-start behavior, and identify application, image, and
              infrastructure constraints before you commit to an integration.
              It is not a compatibility guarantee or a production deployment
              engagement.
            </p>
            <div className="flex flex-wrap gap-3">
              <Link
                href="/assessment"
                className="rounded-md bg-[var(--color-fg)] px-5 py-3 font-medium text-[var(--color-bg)] transition hover:bg-white focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-[var(--color-accent)]"
              >
                Prerequisites and deliverables
              </Link>
              <a
                href="/jvm-cold-start-feasibility-assessment.txt"
                download
                className="rounded-md border border-[var(--color-border)] px-5 py-3 font-medium transition hover:border-[var(--color-fg-faint)] focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-[var(--color-accent)]"
              >
                Download one-page brief
              </a>
            </div>
          </div>
        </section>

        <section className="mb-16" aria-labelledby="project-progress">
          <h2
            id="project-progress"
            className="mb-6 text-2xl font-semibold tracking-tight"
          >
            Project progress
          </h2>
          <GitHubStats
            owner="ip888"
            repo="rust-nano-vm"
            fallbackStars={0}
            fallbackForks={0}
          />
        </section>

        <footer className="mt-24 border-t border-[var(--color-border)] pt-8 text-sm text-[var(--color-fg-faint)]">
          <nav aria-label="Footer" className="flex flex-wrap gap-x-6 gap-y-2">
            <a
              href="https://github.com/ip888/rust-nano-vm"
              className="transition hover:text-[var(--color-fg)] focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-[var(--color-accent)]"
            >
              GitHub
            </a>
            <a
              href="https://github.com/ip888/rust-nano-vm/tree/main/docs/prototypes"
              className="transition hover:text-[var(--color-fg)] focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-[var(--color-accent)]"
            >
              Prototype docs
            </a>
            <Link
              href="/assessment"
              className="transition hover:text-[var(--color-fg)] focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-[var(--color-accent)]"
            >
              Assessment
            </Link>
            <span>Licensed Apache-2.0 OR MIT.</span>
          </nav>
        </footer>
      </main>
    </>
  );
}

function Metric({
  label,
  value,
  detail,
}: {
  label: string;
  value: string;
  detail: string;
}) {
  return (
    <div className="rounded-lg border border-[var(--color-border)] bg-[var(--color-bg-elev)] p-6">
      <div className="mb-1 text-xs uppercase tracking-wider text-[var(--color-fg-faint)]">
        {label}
      </div>
      <div className="mb-2 text-3xl font-semibold tracking-tight">
        {value}
      </div>
      <div className="text-sm text-[var(--color-fg-dim)]">{detail}</div>
    </div>
  );
}
