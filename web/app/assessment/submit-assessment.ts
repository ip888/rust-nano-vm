import {
  assessmentLeadSchema,
  describeAssessmentErrors,
} from "../lib/assessment-fields";
import { buildAssessmentMailto } from "../lib/assessment-mailto";

type SubmitOptions = {
  webhookConfigured: boolean;
  submissionId: string;
  openEmail: (href: string) => void;
  navigate: (path: string) => void;
  fetcher?: typeof fetch;
};

export type AssessmentSubmissionResult =
  | { kind: "email" }
  | { kind: "accepted" }
  | { kind: "error"; message: string };

export async function submitAssessmentForm(
  form: FormData,
  options: SubmitOptions,
): Promise<AssessmentSubmissionResult> {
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
    return {
      kind: "error",
      message: describeAssessmentErrors(parsed.error),
    };
  }

  if (!options.webhookConfigured) {
    options.openEmail(buildAssessmentMailto(parsed.data));
    return { kind: "email" };
  }

  try {
    const response = await (options.fetcher ?? fetch)("/api/assessment", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        ...parsed.data,
        submissionId: options.submissionId,
      }),
    });
    if (!response.ok) {
      const body = (await response.json().catch(() => null)) as
        | { error?: { message?: string } }
        | null;
      return {
        kind: "error",
        message:
          body?.error?.message ??
          "The request was not accepted. Please try again or email support@nanovm.app.",
      };
    }

    options.navigate("/assessment/success");
    return { kind: "accepted" };
  } catch (submitError) {
    return {
      kind: "error",
      message:
        submitError instanceof Error
          ? submitError.message
          : "The request was not accepted. Please email support@nanovm.app.",
    };
  }
}
