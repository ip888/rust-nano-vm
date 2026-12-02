import { NextResponse } from "next/server";
import {
  assessmentSubmissionSchema,
  BodyTooLargeError,
  CoarseRateLimiter,
  describeAssessmentErrors,
  deliverAssessmentLead,
  getClientIp,
  getWebhookTimeout,
  parseExternalUrl,
  readJsonBody,
} from "@/app/lib/assessment-lead";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";

const limiter = new CoarseRateLimiter();

function jsonError(
  status: number,
  code: string,
  message: string,
  headers?: Record<string, string>,
) {
  return NextResponse.json(
    { error: { code, message } },
    {
      status,
      headers: {
        "cache-control": "no-store",
        "referrer-policy": "no-referrer",
        "x-content-type-options": "nosniff",
        ...headers,
      },
    },
  );
}

export async function POST(request: Request) {
  const contentType = request.headers.get("content-type")?.split(";", 1)[0];
  if (contentType !== "application/json") {
    return jsonError(
      415,
      "UNSUPPORTED_MEDIA_TYPE",
      "Submit the form as application/json.",
    );
  }

  const rate = limiter.check(getClientIp(request.headers));
  if (!rate.allowed) {
    return jsonError(
      429,
      "RATE_LIMITED",
      "Too many requests. Please wait before trying again.",
      {
        "retry-after": String(rate.retryAfter),
        "ratelimit-limit": String(rate.limit),
        "ratelimit-remaining": "0",
        "ratelimit-reset": String(Math.ceil(rate.resetAt / 1_000)),
      },
    );
  }

  let rawBody: unknown;
  try {
    rawBody = await readJsonBody(request);
  } catch (error) {
    if (error instanceof BodyTooLargeError) {
      return jsonError(
        413,
        "BODY_TOO_LARGE",
        "The assessment form payload is too large.",
      );
    }
    return jsonError(400, "INVALID_JSON", "The request body is not valid JSON.");
  }

  const parsed = assessmentSubmissionSchema.safeParse(rawBody);
  if (!parsed.success) {
    return jsonError(
      422,
      "INVALID_ASSESSMENT",
      `${describeAssessmentErrors(parsed.error)} Unknown fields, files, and source uploads are not accepted.`,
      {
        "ratelimit-limit": String(rate.limit),
        "ratelimit-remaining": String(rate.remaining),
        "ratelimit-reset": String(Math.ceil(rate.resetAt / 1_000)),
      },
    );
  }

  const webhookUrl = parseExternalUrl(process.env.ASSESSMENT_WEBHOOK_URL, {
    allowLocalhost: process.env.NODE_ENV === "development",
  });
  if (!webhookUrl) {
    return jsonError(
      503,
      "INTAKE_NOT_CONFIGURED",
      "Assessment intake is not configured. Please email support@nanovm.app.",
    );
  }

  const timeoutMs = getWebhookTimeout(
    process.env.ASSESSMENT_WEBHOOK_TIMEOUT_MS,
  );
  if (timeoutMs === null) {
    return jsonError(
      503,
      "INTAKE_CONFIGURATION_ERROR",
      "Assessment intake is temporarily unavailable. Please email support@nanovm.app.",
    );
  }

  const { submissionId, ...lead } = parsed.data;
  const result = await deliverAssessmentLead(lead, submissionId, {
    url: webhookUrl,
    token: process.env.ASSESSMENT_WEBHOOK_TOKEN,
    timeoutMs,
  });

  if (!result.ok) {
    return jsonError(
      result.reason === "timeout" ? 504 : 502,
      result.reason === "timeout" ? "WEBHOOK_TIMEOUT" : "WEBHOOK_REJECTED",
      "We could not deliver your assessment request. It was not accepted; please try again or email support@nanovm.app.",
    );
  }

  return NextResponse.json(
    { accepted: true },
    {
      status: 202,
      headers: {
        "cache-control": "no-store",
        "referrer-policy": "no-referrer",
        "x-content-type-options": "nosniff",
        "ratelimit-limit": String(rate.limit),
        "ratelimit-remaining": String(rate.remaining),
        "ratelimit-reset": String(Math.ceil(rate.resetAt / 1_000)),
      },
    },
  );
}
