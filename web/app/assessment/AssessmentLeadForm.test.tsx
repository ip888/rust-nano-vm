import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { AssessmentLeadForm } from "./AssessmentLeadForm";

vi.mock("next/navigation", () => ({
  useRouter: () => ({ push: vi.fn() }),
}));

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
});
