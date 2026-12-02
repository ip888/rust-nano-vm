"use client";

import { useRef, useState, type FormEvent } from "react";
import { useRouter } from "next/navigation";

type Props = {
  developmentFallback: boolean;
};

export function AssessmentLeadForm({ developmentFallback }: Props) {
  const router = useRouter();
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const submissionId = useRef<string | null>(null);

  if (developmentFallback) {
    return (
      <div className="rounded-lg border border-amber-900/60 bg-amber-950/20 p-6">
        <p className="font-medium">Webhook intake is not configured in this development environment.</p>
        <p className="mt-2 text-sm text-[var(--color-fg-dim)]">
          Use the same assessment details in an email; no form submission will
          be pretended to succeed.
        </p>
        <a
          className="mt-5 inline-flex rounded-md bg-[var(--color-accent)] px-5 py-3 font-medium text-black"
          href="mailto:support@nanovm.app?subject=JVM%20Cold-Start%20Feasibility%20Assessment"
        >
          Email assessment request
        </a>
      </div>
    );
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setSubmitting(true);
    setError(null);
    submissionId.current ??= crypto.randomUUID();
    const form = new FormData(event.currentTarget);
    const payload = {
      submissionId: submissionId.current,
      fullName: form.get("fullName"),
      workEmail: form.get("workEmail"),
      company: form.get("company"),
      role: form.get("role"),
      workload: form.get("workload"),
      currentColdStart: form.get("currentColdStart"),
      environment: form.get("environment"),
      readiness: form.get("readiness"),
      successCriteria: form.get("successCriteria"),
      notes: form.get("notes"),
      optIn: form.get("optIn") === "on",
      website: form.get("website"),
    };

    try {
      const response = await fetch("/api/assessment", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(payload),
      });
      if (!response.ok) {
        const body = (await response.json().catch(() => null)) as
          | { error?: { message?: string } }
          | null;
        throw new Error(
          body?.error?.message ??
            "The request was not accepted. Please try again or email support@nanovm.app.",
        );
      }
      router.push("/assessment/success");
    } catch (submitError) {
      setError(
        submitError instanceof Error
          ? submitError.message
          : "The request was not accepted. Please email support@nanovm.app.",
      );
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <form className="grid gap-5" onSubmit={submit}>
      <div className="sr-only" aria-hidden="true">
        <label htmlFor="website">Leave this field empty</label>
        <input
          id="website"
          name="website"
          type="text"
          tabIndex={-1}
          autoComplete="off"
        />
      </div>
      <div className="grid gap-5 md:grid-cols-2">
        <Field label="Full name" name="fullName" autoComplete="name" required />
        <Field
          label="Work email"
          name="workEmail"
          type="email"
          autoComplete="email"
          required
        />
        <Field label="Company" name="company" autoComplete="organization" required />
        <Field label="Role" name="role" autoComplete="organization-title" />
      </div>
      <label className="grid gap-2 text-sm font-medium">
        Java workload
        <select
          className="rounded-md border border-[var(--color-border)] bg-[var(--color-bg)] px-3 py-3 text-[var(--color-fg)]"
          name="workload"
          defaultValue="spring-boot"
          required
        >
          <option value="spring-boot">Spring Boot</option>
          <option value="quarkus">Quarkus</option>
          <option value="micronaut">Micronaut</option>
          <option value="other-java">Other JVM workload</option>
        </select>
      </label>
      <Field
        label="Current cold-start baseline"
        name="currentColdStart"
        placeholder="For example, 8-12 seconds p50 from process start to readiness"
        maxLength={240}
      />
      <TextArea
        label="Target environment"
        name="environment"
        hint="Linux distribution, architecture, Java/JVM version, KVM availability, and deployment platform."
        maxLength={500}
        required
      />
      <TextArea
        label="Readiness signal"
        name="readiness"
        hint="Describe the existing health endpoint, log event, or probe used to measure readiness."
        maxLength={500}
        required
      />
      <TextArea
        label="One measurable success criterion"
        name="successCriteria"
        hint="For example, p50 ready time under 1 second for an agreed representative scenario."
        maxLength={1000}
        required
      />
      <TextArea
        label="Additional non-sensitive qualification notes"
        name="notes"
        hint="Do not include credentials, secrets, personal data, production data, code, binaries, or other application artifacts."
        maxLength={2000}
      />
      <label className="flex items-start gap-3 text-sm leading-relaxed text-[var(--color-fg-dim)]">
        <input
          className="mt-1"
          type="checkbox"
          name="optIn"
          required
        />
        <span>
          I explicitly agree that nanovm may use these details to contact me
          about this assessment. I have not included secrets, production
          data, or application source/artifacts.
        </span>
      </label>
      {error && (
        <p
          role="alert"
          className="rounded-md border border-red-800 bg-red-950/40 p-4 text-sm text-red-200"
        >
          {error}
        </p>
      )}
      <button
        type="submit"
        disabled={submitting}
        className="w-fit rounded-md bg-[var(--color-accent)] px-5 py-3 font-medium text-black transition hover:bg-[#6aaaff] disabled:cursor-wait disabled:opacity-60"
      >
        {submitting ? "Submitting…" : "Request assessment review"}
      </button>
      <p className="text-xs leading-relaxed text-[var(--color-fg-faint)]">
        This form does not upload code or application artifacts. A submission
        is only confirmed after the configured receiver acknowledges delivery.
      </p>
    </form>
  );
}

function Field({
  label,
  name,
  type = "text",
  ...props
}: {
  label: string;
  name: string;
  type?: string;
  autoComplete?: string;
  placeholder?: string;
  maxLength?: number;
  required?: boolean;
}) {
  return (
    <label className="grid gap-2 text-sm font-medium">
      {label}
      <input
        className="rounded-md border border-[var(--color-border)] bg-[var(--color-bg)] px-3 py-3 text-[var(--color-fg)]"
        name={name}
        type={type}
        {...props}
      />
    </label>
  );
}

function TextArea({
  label,
  name,
  hint,
  ...props
}: {
  label: string;
  name: string;
  hint: string;
  maxLength: number;
  required?: boolean;
}) {
  return (
    <label className="grid gap-2 text-sm font-medium">
      {label}
      <textarea
        className="min-h-28 rounded-md border border-[var(--color-border)] bg-[var(--color-bg)] px-3 py-3 text-[var(--color-fg)]"
        name={name}
        {...props}
      />
      <span className="font-normal text-[var(--color-fg-faint)]">{hint}</span>
    </label>
  );
}
