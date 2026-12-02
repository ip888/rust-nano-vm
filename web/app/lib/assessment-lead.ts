import { isIP } from "node:net";
import { z } from "zod";

export const MAX_ASSESSMENT_BODY_BYTES = 12 * 1024;
export const ASSESSMENT_RATE_LIMIT = 5;
export const ASSESSMENT_RATE_WINDOW_MS = 15 * 60 * 1000;

export const assessmentLeadSchema = z
  .object({
    fullName: z.string().trim().min(2).max(100),
    workEmail: z.string().trim().toLowerCase().email().max(254),
    company: z.string().trim().min(2).max(160),
    role: z.string().trim().max(120).default(""),
    workload: z.enum(["spring-boot", "quarkus", "micronaut", "other-java"]),
    currentColdStart: z.string().trim().max(240).default(""),
    environment: z.string().trim().min(5).max(500),
    readiness: z.string().trim().min(1).max(500),
    successCriteria: z.string().trim().min(10).max(1_000),
    notes: z.string().trim().max(2_000).default(""),
    optIn: z.literal(true),
    website: z.literal(""),
  })
  .strict();

export const assessmentSubmissionSchema = assessmentLeadSchema.extend({
  submissionId: z.uuid(),
});

export type AssessmentLead = z.infer<typeof assessmentLeadSchema>;

export class BodyTooLargeError extends Error {}

export function describeAssessmentErrors(error: z.ZodError): string {
  const labels: Record<string, string> = {
    fullName: "Full name",
    workEmail: "Work email",
    company: "Company",
    role: "Role",
    workload: "Java workload",
    currentColdStart: "Current cold-start baseline",
    environment: "Target environment",
    readiness: "Readiness signal",
    successCriteria: "Success criterion",
    notes: "Additional notes",
    optIn: "Contact consent",
    website: "Spam check",
    submissionId: "Submission identifier",
  };

  const details = error.issues.slice(0, 4).map((issue) => {
    if (issue.code === "unrecognized_keys") {
      return `Unknown field(s): ${issue.keys.join(", ")}`;
    }
    const field = issue.path.length
      ? labels[String(issue.path[0])] ?? issue.path.join(".")
      : "Form";
    return `${field}: ${issue.message}`;
  });

  return `Review the form. ${details.join("; ")}.`;
}

export async function readJsonBody(
  request: Request,
  limit = MAX_ASSESSMENT_BODY_BYTES,
): Promise<unknown> {
  const declaredLength = Number(request.headers.get("content-length"));
  if (Number.isFinite(declaredLength) && declaredLength > limit) {
    throw new BodyTooLargeError("Request body is too large");
  }

  const reader = request.body?.getReader();
  if (!reader) {
    throw new SyntaxError("Request body is required");
  }

  const chunks: Uint8Array[] = [];
  let length = 0;
  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    length += value.byteLength;
    if (length > limit) {
      await reader.cancel();
      throw new BodyTooLargeError("Request body is too large");
    }
    chunks.push(value);
  }

  const bytes = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) {
    bytes.set(chunk, offset);
    offset += chunk.byteLength;
  }

  return JSON.parse(new TextDecoder().decode(bytes));
}

type RateLimitEntry = { count: number; resetAt: number };

export class CoarseRateLimiter {
  private readonly entries = new Map<string, RateLimitEntry>();
  private lastCleanupAt = 0;

  constructor(
    private readonly limit = ASSESSMENT_RATE_LIMIT,
    private readonly windowMs = ASSESSMENT_RATE_WINDOW_MS,
    private readonly maxEntries = 10_000,
    private readonly cleanupIntervalMs = 60_000,
  ) {}

  check(key: string, now = Date.now()) {
    if (now - this.lastCleanupAt >= this.cleanupIntervalMs) {
      for (const [entryKey, value] of this.entries) {
        if (value.resetAt <= now) this.entries.delete(entryKey);
      }
      this.lastCleanupAt = now;
    }

    let entry = this.entries.get(key);
    if (!entry || now >= entry.resetAt) {
      if (!entry && this.entries.size >= this.maxEntries) {
        const resetAt = now + this.windowMs;
        return {
          allowed: false,
          limit: this.limit,
          remaining: 0,
          resetAt,
          retryAfter: Math.max(1, Math.ceil((resetAt - now) / 1_000)),
        };
      }
      entry = { count: 0, resetAt: now + this.windowMs };
      this.entries.set(key, entry);
    }

    entry.count += 1;

    return {
      allowed: entry.count <= this.limit,
      limit: this.limit,
      remaining: Math.max(0, this.limit - entry.count),
      resetAt: entry.resetAt,
      retryAfter: Math.max(1, Math.ceil((entry.resetAt - now) / 1_000)),
    };
  }
}

export function getClientIp(headers: Headers): string {
  const flyClientIp = headers.get("fly-client-ip")?.trim();
  return flyClientIp && isIP(flyClientIp) ? flyClientIp : "unattributed";
}

export function parseExternalUrl(
  value: string | undefined,
  options: { allowLocalhost: boolean },
): URL | null {
  if (!value) return null;
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    return null;
  }

  const localhost = ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname);
  if (url.username || url.password) return null;
  if (url.protocol === "https:") return url;
  if (options.allowLocalhost && url.protocol === "http:" && localhost) return url;
  return null;
}

export function getWebhookTimeout(raw: string | undefined): number | null {
  if (!raw) return 8_000;
  const timeout = Number(raw);
  return Number.isInteger(timeout) && timeout >= 1_000 && timeout <= 20_000
    ? timeout
    : null;
}

type WebhookOptions = {
  url: URL;
  token?: string;
  timeoutMs: number;
};

export async function deliverAssessmentLead(
  lead: AssessmentLead,
  requestId: string,
  options: WebhookOptions,
  fetcher: typeof fetch = fetch,
): Promise<{ ok: true } | { ok: false; reason: "timeout" | "rejected" }> {
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), options.timeoutMs);

  try {
    const response = await fetcher(options.url, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "user-agent": "nanovm-assessment-intake/1",
        ...(options.token
          ? { authorization: `Bearer ${options.token}` }
          : {}),
      },
      body: JSON.stringify({
        event: "assessment.lead",
        requestId,
        submittedAt: new Date().toISOString(),
        source: "https://nanovm.app/assessment",
        lead,
      }),
      cache: "no-store",
      redirect: "error",
      signal: controller.signal,
    });

    await response.body?.cancel();
    return response.ok ? { ok: true } : { ok: false, reason: "rejected" };
  } catch (error) {
    return {
      ok: false,
      reason:
        error instanceof Error && error.name === "AbortError"
          ? "timeout"
          : "rejected",
    };
  } finally {
    clearTimeout(timeout);
  }
}
