import { z } from "zod";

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
