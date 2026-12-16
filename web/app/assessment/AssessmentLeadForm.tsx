"use client";

import { useRef, useState, type FormEvent } from "react";
import { useRouter } from "next/navigation";
import {
  assessmentLeadSchema,
  describeAssessmentErrors,
} from "../lib/assessment-fields";
import { buildAssessmentMailto } from "../lib/assessment-mailto";

type Props = {
  webhookConfigured: boolean;
};

export function AssessmentLeadForm({ webhookConfigured }: Props) {
  const router = useRouter();
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [emailOpened, setEmailOpened] = useState(false);
  const submissionId = useRef<string | null>(null);

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setSubmitting(true);
    setError(null);
    const form = new FormData(event.currentTarget);
    const parsed = assessmentLeadSchema.safeParse({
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
    });

    if (!parsed.success) {
      setError(describeAssessmentErrors(parsed.error));
      setSubmitting(false);
      return;
    }

    if (!webhookConfigured) {
      setEmailOpened(true);
      window.location.href = buildAssessmentMailto(parsed.data);
      setSubmitting(false);
      return;
    }

    submissionId.current ??= crypto.randomUUID();

    try {
      const response = await fetch("/api/assessment", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          ...parsed.data,
          submissionId: submissionId.current,
        }),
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
        <Field
          label="Full name"
          name="fullName"
          autoComplete="name"
          minLength={2}
          maxLength={100}
          required
        />
        <Field
          label="Work email"
          name="workEmail"
          type="email"
          autoComplete="email"
          maxLength={254}
          required
        />
        <Field
          label="Company"
          name="company"
          autoComplete="organization"
          minLength={2}
          maxLength={160}
          required
        />
        <Field
          label="Role"
          name="role"
          autoComplete="organization-title"
          maxLength={120}
        />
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
        minLength={5}
        maxLength={500}
        required
      />
      <TextArea
        label="Readiness signal"
        name="readiness"
        hint="Describe the existing health endpoint, log event, or probe used to measure readiness."
        minLength={1}
        maxLength={500}
        required
      />
      <TextArea
        label="One measurable success criterion"
        name="successCriteria"
        hint="For example, p50 ready time under 1 second for an agreed representative scenario."
        minLength={10}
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
      {!webhookConfigured && emailOpened && (
        <p
          role="status"
          className="rounded-md border border-emerald-800 bg-emerald-950/40 p-4 text-sm text-emerald-200"
        >
          Your email client should open with a completed draft. Review it and
          send the email to support@nanovm.app to complete your submission.
        </p>
      )}
      <button
        type="submit"
        disabled={submitting}
        className="w-fit rounded-md bg-[var(--color-accent)] px-5 py-3 font-medium text-black transition hover:bg-[#6aaaff] disabled:cursor-wait disabled:opacity-60"
      >
        {submitting
          ? "Preparing…"
          : webhookConfigured
            ? "Request assessment review"
            : "Compose assessment email"}
      </button>
      <p className="text-xs leading-relaxed text-[var(--color-fg-faint)]">
        {webhookConfigured
          ? "This form does not upload code or application artifacts. A submission is only confirmed after the configured receiver acknowledges delivery."
          : "This form does not upload code or application artifacts. It opens a prefilled email in your default mail client; sending that email completes the submission."}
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
  minLength?: number;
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
  minLength?: number;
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
