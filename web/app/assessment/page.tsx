import type { Metadata } from "next";
import Link from "next/link";
import { AssessmentLeadForm } from "./AssessmentLeadForm";
import { parseExternalUrl } from "@/app/lib/assessment-lead";

export const dynamic = "force-dynamic";

export const metadata: Metadata = {
  title: "JVM Cold-Start Feasibility Assessment",
  description:
    "A paid technical assessment for one representative JVM workload on Linux x86_64 with KVM.",
  alternates: {
    canonical: "https://nanovm.app/assessment",
  },
  openGraph: {
    title: "JVM Cold-Start Feasibility Assessment · nanovm",
    description:
      "A paid technical assessment for one representative JVM workload on Linux x86_64 with KVM.",
    url: "https://nanovm.app/assessment",
  },
  twitter: {
    title: "JVM Cold-Start Feasibility Assessment · nanovm",
    description:
      "A paid technical assessment for one representative JVM workload on Linux x86_64 with KVM.",
  },
};

const prerequisites = [
  "One representative Java workload with a reproducible build and a documented readiness check.",
  "A Linux x86_64 environment with Intel VT-x or AMD-V, /dev/kvm access, and delegated cgroup v2 support for KVM fleet testing.",
  "Permission to run the workload and collect CPU, memory, startup, and readiness measurements in an agreed non-production environment.",
  "An explicit test scenario and success criteria agreed before the assessment starts.",
];

const deliverables = [
  "A written feasibility verdict for the scoped workload: suitable, suitable with remediation, blocked, or not yet supported.",
  "A measured cold-boot and warm snapshot/restore comparison, including host, guest, JVM, and workload context.",
  "A reproducible benchmark record and the warmup/readiness assumptions used for the result.",
  "A prioritized list of compatibility, networking, storage, security, and operations constraints.",
  "A recommended next step: stop, targeted prototype, or a separately scoped integration engagement.",
];

const exclusions = [
  "A guarantee that every JDK, framework, dependency, JVM option, or application will work.",
  "A production deployment, production hardening, application remediation, or database migration.",
  "A production SLA, guaranteed latency, availability commitment, or guaranteed response time.",
  "Hosted application upload, hosted code execution, multi-tenant SaaS, or self-service provisioning.",
  "Third-party database, security, compliance, or licensing work. Customer databases remain in the customer's environment.",
];

const steps = [
  {
    title: "Qualification",
    text: "Review the workload, environment, readiness signal, and success criteria. Decline or narrow the scope when prerequisites cannot be verified.",
  },
  {
    title: "Reproduction",
    text: "Run the scoped workload in an agreed lab environment and document host and guest configuration.",
  },
  {
    title: "Warmup and measurement",
    text: "Capture a warmed snapshot, restore representative forks, and compare measured readiness against a fresh cold boot.",
  },
  {
    title: "Readout",
    text: "Deliver the findings, limitations, risk register, and recommended next step without presenting prototype numbers as guarantees.",
  },
];

export default function AssessmentPage() {
  const developmentFallback =
    process.env.NODE_ENV === "development" &&
    !parseExternalUrl(process.env.ASSESSMENT_WEBHOOK_URL, {
      allowLocalhost: true,
    });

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
        <nav aria-label="Breadcrumb" className="mb-12 text-sm text-[var(--color-fg-faint)]">
          <Link
            href="/"
            className="transition hover:text-[var(--color-fg)] focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-[var(--color-accent)]"
          >
            nanovm
          </Link>
          <span aria-hidden="true"> / </span>
          <span aria-current="page">assessment</span>
        </nav>

        <header className="mb-16">
          <p className="mb-4 text-xs font-medium uppercase tracking-wider text-[var(--color-accent)]">
            Paid, fixed-scope technical engagement
          </p>
          <h1 className="mb-6 text-4xl font-semibold leading-tight tracking-tight md:text-6xl">
            JVM Cold-Start Feasibility Assessment
          </h1>
          <p className="max-w-3xl text-lg leading-relaxed text-[var(--color-fg-dim)] md:text-xl">
            Determine whether KVM snapshot/restore and fork-many can reduce
            startup latency for one representative Java workload. Scope,
            commercial terms, data handling, and acceptance criteria are agreed
            in writing before work begins.
          </p>
          <div className="mt-8 flex flex-wrap gap-3">
            <a
              href="mailto:support@nanovm.app?subject=JVM%20Cold-Start%20Feasibility%20Assessment"
              className="rounded-md bg-[var(--color-accent)] px-5 py-3 font-medium text-black transition hover:bg-[#6aaaff] focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-[var(--color-accent)]"
            >
              Discuss your workload
            </a>
            <a
              href="/jvm-cold-start-feasibility-assessment.txt"
              download
              className="rounded-md border border-[var(--color-border)] px-5 py-3 font-medium transition hover:border-[var(--color-fg-faint)] focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-[var(--color-accent)]"
            >
              Download one-page brief
            </a>
          </div>
        </header>

        <section
          aria-labelledby="process-heading"
          className="mb-16 rounded-lg border border-[var(--color-border)] bg-[var(--color-bg-elev)] p-7 md:p-8"
        >
          <h2 id="process-heading" className="mb-7 text-2xl font-semibold tracking-tight">
            Assessment process
          </h2>
          <ol className="grid gap-6 md:grid-cols-2">
            {steps.map((step, index) => (
              <li key={step.title} className="flex gap-4">
                <span
                  className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full border border-[var(--color-border)] font-mono text-sm text-[var(--color-accent)]"
                  aria-hidden="true"
                >
                  {index + 1}
                </span>
                <div>
                  <h3 className="mb-1 font-semibold">{step.title}</h3>
                  <p className="text-sm leading-relaxed text-[var(--color-fg-dim)]">
                    {step.text}
                  </p>
                </div>
              </li>
            ))}
          </ol>
        </section>

        <div className="mb-16 grid gap-10 md:grid-cols-2">
          <ListSection title="Prerequisites" items={prerequisites} />
          <ListSection title="Deliverables" items={deliverables} />
        </div>

        <section
          aria-labelledby="boundaries-heading"
          className="mb-16 rounded-lg border border-amber-900/60 bg-amber-950/20 p-7 md:p-8"
        >
          <h2 id="boundaries-heading" className="mb-5 text-2xl font-semibold tracking-tight">
            Explicit boundaries
          </h2>
          <ul className="list-disc space-y-3 pl-5 text-[var(--color-fg-dim)]">
            {exclusions.map((item) => (
              <li key={item}>{item}</li>
            ))}
          </ul>
          <p className="mt-6 border-t border-amber-900/60 pt-6 text-sm text-[var(--color-fg-dim)]">
            Existing public measurements are evidence from specific prototype
            runs, not service commitments. The assessment does not include an
            SLA; any production support would require a separate agreement.
          </p>
        </section>

        <section
          aria-labelledby="evidence-heading"
          className="mb-16"
        >
          <h2 id="evidence-heading" className="mb-5 text-2xl font-semibold tracking-tight">
            Current public evidence
          </h2>
          <p className="max-w-3xl leading-relaxed text-[var(--color-fg-dim)]">
            The current JVM prototype is Spring Boot 3.x Spring Petclinic with
            JDK 21 on Linux x86_64 with KVM. A warmed snapshot restored 20 forks
            with 3.37 ms p50 and zero failures in that measurement run. These
            results establish a starting hypothesis, not universal compatibility
            or a latency guarantee for another workload.
          </p>
          <div className="mt-6 flex flex-wrap gap-x-6 gap-y-3">
            <a
              href="https://github.com/ip888/rust-nano-vm/blob/main/BENCHMARKS.md#4-spring-petclinic-end-to-end--warm-restore-nanovm-jvm-bench---forks-20"
              className="text-[var(--color-accent)] underline underline-offset-4 hover:text-[#6aaaff] focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-[var(--color-accent)]"
            >
              Benchmark methodology
            </a>
            <a
              href="https://github.com/ip888/rust-nano-vm/blob/main/docs/prototypes/petclinic.md"
              className="text-[var(--color-accent)] underline underline-offset-4 hover:text-[#6aaaff] focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-[var(--color-accent)]"
            >
              Prototype guide
            </a>
          </div>
        </section>

        <section className="rounded-lg border border-[var(--color-border)] bg-[var(--color-bg-elev)] p-7 md:p-8">
          <h2 className="mb-3 text-2xl font-semibold tracking-tight">
            Request a qualification review
          </h2>
          <p className="mb-6 max-w-2xl text-[var(--color-fg-dim)]">
            Share a workload summary, target environment, readiness signal,
            and one measurable success criterion. Provide only non-sensitive
            qualification details; do not attach or paste application code,
            artifacts, credentials, secrets, or production data.
          </p>
          <AssessmentLeadForm developmentFallback={developmentFallback} />
        </section>

        <footer className="mt-16 border-t border-[var(--color-border)] pt-8 text-sm text-[var(--color-fg-faint)]">
          <Link
            href="/"
            className="transition hover:text-[var(--color-fg)] focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-[var(--color-accent)]"
          >
            Return to nanovm
          </Link>
        </footer>
      </main>
    </>
  );
}

function ListSection({ title, items }: { title: string; items: string[] }) {
  const headingId = title.toLowerCase().replaceAll(" ", "-");

  return (
    <section aria-labelledby={headingId}>
      <h2 id={headingId} className="mb-5 text-2xl font-semibold tracking-tight">
        {title}
      </h2>
      <ul className="list-disc space-y-3 pl-5 text-[var(--color-fg-dim)]">
        {items.map((item) => (
          <li key={item}>{item}</li>
        ))}
      </ul>
    </section>
  );
}
