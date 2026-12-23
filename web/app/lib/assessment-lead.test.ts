import { describe, expect, it } from "vitest";
import {
  assessmentLeadSchema,
  assessmentSubmissionSchema,
  BodyTooLargeError,
  CoarseRateLimiter,
  deliverAssessmentLead,
  describeAssessmentErrors,
  getClientIp,
  getWebhookTimeout,
  parseExternalUrl,
  readJsonBody,
} from "./assessment-lead";
import { buildAssessmentMailto } from "./assessment-mailto";

const validLead = {
  fullName: "Ada Lovelace",
  workEmail: "ADA@example.com",
  company: "Analytical Engines",
  role: "Platform lead",
  workload: "spring-boot",
  currentColdStart: "12 seconds p50",
  environment: "Linux x86_64, Java 21, OpenJDK, Kubernetes with KVM access",
  readiness: "Existing /actuator/health readiness endpoint",
  successCriteria: "Achieve a measured ready-time p50 below one second.",
  notes: "",
  optIn: true,
  website: "",
};

describe("assessment lead schema", () => {
  it("normalizes valid contact data", () => {
    expect(assessmentLeadSchema.parse(validLead).workEmail).toBe(
      "ada@example.com",
    );
  });

  it("rejects unknown fields including attempted uploads", () => {
    expect(
      assessmentLeadSchema.safeParse({
        ...validLead,
        sourceArchive: "application.zip",
      }).success,
    ).toBe(false);
  });

  it("requires explicit consent and an empty honeypot", () => {
    expect(
      assessmentLeadSchema.safeParse({ ...validLead, optIn: false }).success,
    ).toBe(false);
    expect(
      assessmentLeadSchema.safeParse({
        ...validLead,
        website: "spam.example",
      }).success,
    ).toBe(false);
  });
});

describe("email intake", () => {
  it("encodes a readable prefilled assessment email", () => {
    const href = buildAssessmentMailto(
      assessmentLeadSchema.parse({
        ...validLead,
        company: "A&B Systems",
        notes: "Includes readiness + cost questions.",
      }),
    );
    const url = new URL(href);

    expect(url.protocol).toBe("mailto:");
    expect(url.pathname).toBe("support@nanovm.app");
    expect(url.searchParams.get("subject")).toBe(
      "JVM assessment request: A&B Systems (Spring Boot)",
    );
    expect(url.searchParams.get("body")).toContain(
      "Current cold-start baseline: 12 seconds p50",
    );
    expect(url.searchParams.get("body")).toContain(
      "Additional qualification notes: Includes readiness + cost questions.",
    );
    expect(href).toContain("A%26B%20Systems");
    expect(href).toContain("readiness%20%2B%20cost%20questions");
  });

  it("removes line breaks from the subject", () => {
    const href = buildAssessmentMailto(
      assessmentLeadSchema.parse({
        ...validLead,
        company: "Example\r\nBcc: attacker@example.test",
      }),
    );

    expect(new URL(href).searchParams.get("subject")).toBe(
      "JVM assessment request: Example Bcc: attacker@example.test (Spring Boot)",
    );
  });
});

describe("request controls", () => {
  it("enforces the body limit while reading", async () => {
    const request = new Request("https://nanovm.app/api/assessment", {
      method: "POST",
      body: JSON.stringify({ value: "x".repeat(50) }),
    });
    await expect(readJsonBody(request, 20)).rejects.toBeInstanceOf(
      BodyTooLargeError,
    );
  });

  it("does not trust spoofable forwarded-IP headers", () => {
    expect(
      getClientIp(new Headers({ "x-forwarded-for": "203.0.113.2" })),
    ).toBe("unattributed");
    expect(getClientIp(new Headers({ "fly-client-ip": "203.0.113.2" }))).toBe(
      "203.0.113.2",
    );
  });

  it("blocks requests after the coarse per-IP threshold", () => {
    const limiter = new CoarseRateLimiter(2, 1_000);
    expect(limiter.check("203.0.113.2", 1).allowed).toBe(true);
    expect(limiter.check("203.0.113.2", 2).allowed).toBe(true);
    expect(limiter.check("203.0.113.2", 3).allowed).toBe(false);
    expect(limiter.check("203.0.113.2", 1_002).allowed).toBe(true);
  });

  it("bounds the number of active IP buckets", () => {
    const limiter = new CoarseRateLimiter(5, 1_000, 2, 60_000);
    expect(limiter.check("203.0.113.1", 1).allowed).toBe(true);
    expect(limiter.check("203.0.113.2", 2).allowed).toBe(true);
    expect(limiter.check("203.0.113.3", 3).allowed).toBe(false);
    expect(limiter.check("203.0.113.3", 60_003).allowed).toBe(true);
  });

  it("requires HTTPS for external configuration", () => {
    expect(
      parseExternalUrl("https://hooks.example.test/lead", {
        allowLocalhost: false,
      })?.protocol,
    ).toBe("https:");
    expect(
      parseExternalUrl("http://example.test/lead", {
        allowLocalhost: true,
      }),
    ).toBeNull();
    expect(
      parseExternalUrl("http://localhost:8080/lead", {
        allowLocalhost: true,
      })?.hostname,
    ).toBe("localhost");
  });

  it("rejects invalid timeout configuration", () => {
    expect(getWebhookTimeout(undefined)).toBe(8_000);
    expect(getWebhookTimeout("2500")).toBe(2_500);
    expect(getWebhookTimeout("0")).toBeNull();
    expect(getWebhookTimeout("not-a-number")).toBeNull();
  });
});

describe("submission handling", () => {
  it("requires a client-stable UUID idempotency key", () => {
    expect(
      assessmentSubmissionSchema.safeParse({
        ...validLead,
        submissionId: "not-a-uuid",
      }).success,
    ).toBe(false);
    expect(
      assessmentSubmissionSchema.safeParse({
        ...validLead,
        submissionId: "eb42a3d7-f9d9-4bd8-a2f6-bd3e4e6d77e2",
      }).success,
    ).toBe(true);
  });

  it("describes which field failed validation", () => {
    const result = assessmentSubmissionSchema.safeParse({
      ...validLead,
      submissionId: "eb42a3d7-f9d9-4bd8-a2f6-bd3e4e6d77e2",
      readiness: "",
    });
    expect(result.success).toBe(false);
    if (!result.success) {
      expect(describeAssessmentErrors(result.error)).toContain(
        "Readiness signal",
      );
    }
  });
});

describe("webhook delivery", () => {
  it("returns success only for a 2xx receiver response", async () => {
    const success = await deliverAssessmentLead(
      assessmentLeadSchema.parse(validLead),
      "request-1",
      { url: new URL("https://hooks.example.test/lead"), timeoutMs: 100 },
      async () => new Response(null, { status: 204 }),
    );
    const rejected = await deliverAssessmentLead(
      assessmentLeadSchema.parse(validLead),
      "request-2",
      { url: new URL("https://hooks.example.test/lead"), timeoutMs: 100 },
      async () => new Response(null, { status: 500 }),
    );
    expect(success).toEqual({ ok: true });
    expect(rejected).toEqual({ ok: false, reason: "rejected" });
  });

  it("cancels an unused receiver response body", async () => {
    let cancelled = false;
    const response = new Response(
      new ReadableStream({
        cancel() {
          cancelled = true;
        },
      }),
      { status: 202 },
    );
    await deliverAssessmentLead(
      assessmentLeadSchema.parse(validLead),
      "request-body",
      { url: new URL("https://hooks.example.test/lead"), timeoutMs: 100 },
      async () => response,
    );
    expect(cancelled).toBe(true);
  });

  it("reports receiver timeouts without a success response", async () => {
    const result = await deliverAssessmentLead(
      assessmentLeadSchema.parse(validLead),
      "request-3",
      { url: new URL("https://hooks.example.test/lead"), timeoutMs: 5 },
      (_input, init) =>
        new Promise((_resolve, reject) => {
          init?.signal?.addEventListener("abort", () =>
            reject(new DOMException("aborted", "AbortError")),
          );
        }),
    );
    expect(result).toEqual({ ok: false, reason: "timeout" });
  });
});
