import { describe, expect, it } from "vitest";
import {
  assessmentLeadSchema,
  CoarseRateLimiter,
  deliverAssessmentLead,
  getClientIp,
  getWebhookTimeout,
  parseExternalUrl,
  readJsonBody,
  BodyTooLargeError,
} from "./assessment-lead";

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
