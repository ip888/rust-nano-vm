import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { AssessmentLeadForm } from "./AssessmentLeadForm";
import { submitAssessmentForm } from "./submit-assessment";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ push: vi.fn() }),
}));

function validForm() {
  return new FormData();
}

describe("AssessmentLeadForm", () => {
  it("renders the same qualification fields for email intake", () => {
    const html = renderToStaticMarkup(
      <AssessmentLeadForm webhookConfigured={false} />,
    );

    expect(html).toContain('name="fullName"');
    expect(html).toContain('name="workEmail"');
    expect(html).toContain('name="company"');
    expect(html).toContain('name="workload"');
    expect(html).toContain('name="currentColdStart"');
    expect(html).toContain('name="environment"');
    expect(html).toContain('name="readiness"');
    expect(html).toContain('name="successCriteria"');
    expect(html).toContain('name="notes"');
    expect(html).toContain("Compose assessment email");
    expect(html).toContain(
      "sending that email completes the submission",
    );
    expect(html).not.toContain('action="/api/assessment"');
  });

  it("preserves the webhook acknowledgement behavior when configured", () => {
    const html = renderToStaticMarkup(
      <AssessmentLeadForm webhookConfigured />,
    );

    expect(html).toContain("Request assessment review");
    expect(html).toContain(
      "only confirmed after the configured receiver acknowledges delivery",
    );
    expect(html).not.toContain("Compose assessment email");
  });

  it("opens an encoded draft without posting or navigating in email mode", async () => {
    const form = validForm();
    form.set("fullName", "Ada Lovelace");
    form.set("workEmail", "ada@example.com");
    form.set("company", "A&B Systems");
    form.set("role", "Platform lead");
    form.set("workload", "spring-boot");
    form.set("currentColdStart", "12 seconds p50");
    form.set("environment", "Linux x86_64, Java 21, KVM available");
    form.set("readiness", "GET /actuator/health");
    form.set("successCriteria", "Measured p50 ready time below one second.");
    form.set("notes", "Readiness + cost questions");
    form.set("optIn", "on");
    form.set("website", "");
    const openEmail = vi.fn();
    const navigate = vi.fn();
    const fetcher = vi.fn<typeof fetch>();

    const result = await submitAssessmentForm(form, {
      webhookConfigured: false,
      submissionId: "",
      openEmail,
      navigate,
      fetcher,
    });

    expect(result).toEqual({ kind: "email" });
    expect(openEmail).toHaveBeenCalledOnce();
    expect(openEmail.mock.calls[0][0]).toContain(
      "mailto:support@nanovm.app?subject=",
    );
    expect(openEmail.mock.calls[0][0]).toContain("A%26B%20Systems");
    expect(fetcher).not.toHaveBeenCalled();
    expect(navigate).not.toHaveBeenCalled();
  });

  it("opens nothing for invalid email intake", async () => {
    const openEmail = vi.fn();
    const navigate = vi.fn();
    const fetcher = vi.fn<typeof fetch>();

    const result = await submitAssessmentForm(new FormData(), {
      webhookConfigured: false,
      submissionId: "",
      openEmail,
      navigate,
      fetcher,
    });

    expect(result.kind).toBe("error");
    expect(openEmail).not.toHaveBeenCalled();
    expect(fetcher).not.toHaveBeenCalled();
    expect(navigate).not.toHaveBeenCalled();
  });

  it("does not navigate after a configured webhook failure", async () => {
    const form = validForm();
    form.set("fullName", "Ada Lovelace");
    form.set("workEmail", "ada@example.com");
    form.set("company", "Analytical Engines");
    form.set("role", "");
    form.set("workload", "spring-boot");
    form.set("currentColdStart", "");
    form.set("environment", "Linux x86_64, Java 21, KVM available");
    form.set("readiness", "GET /actuator/health");
    form.set("successCriteria", "Measured p50 ready time below one second.");
    form.set("notes", "");
    form.set("optIn", "on");
    form.set("website", "");
    const openEmail = vi.fn();
    const navigate = vi.fn();
    const fetcher = vi.fn<typeof fetch>(async () =>
      new Response(
        JSON.stringify({
          error: { message: "Receiver did not accept the assessment." },
        }),
        { status: 502 },
      ),
    );

    const result = await submitAssessmentForm(form, {
      webhookConfigured: true,
      submissionId: "eb42a3d7-f9d9-4bd8-a2f6-bd3e4e6d77e2",
      openEmail,
      navigate,
      fetcher,
    });

    expect(result).toEqual({
      kind: "error",
      message: "Receiver did not accept the assessment.",
    });
    expect(fetcher).toHaveBeenCalledOnce();
    expect(openEmail).not.toHaveBeenCalled();
    expect(navigate).not.toHaveBeenCalled();
  });
});
