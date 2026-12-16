import type { AssessmentLead } from "./assessment-fields";

const workloadLabels: Record<AssessmentLead["workload"], string> = {
  "spring-boot": "Spring Boot",
  quarkus: "Quarkus",
  micronaut: "Micronaut",
  "other-java": "Other JVM workload",
};

function singleLine(value: string): string {
  return value.replace(/[\r\n]+/g, " ").trim();
}

export function buildAssessmentMailto(lead: AssessmentLead): string {
  const subject = `JVM assessment request: ${singleLine(lead.company)} (${workloadLabels[lead.workload]})`;
  const body = [
    "Hello nanovm team,",
    "",
    "I would like a qualification review for this JVM workload.",
    "",
    `Full name: ${lead.fullName}`,
    `Work email: ${lead.workEmail}`,
    `Company: ${lead.company}`,
    `Role: ${lead.role || "Not provided"}`,
    `Java workload: ${workloadLabels[lead.workload]}`,
    `Current cold-start baseline: ${lead.currentColdStart || "Not provided"}`,
    `Target environment: ${lead.environment}`,
    `Readiness signal: ${lead.readiness}`,
    `Success criterion: ${lead.successCriteria}`,
    `Additional qualification notes: ${lead.notes || "None"}`,
    "",
    "Consent: I explicitly agree that nanovm may use these non-sensitive details to contact me about this assessment.",
    "I have not included credentials, secrets, production data, application source, or artifacts.",
  ].join("\r\n");

  return `mailto:support@nanovm.app?subject=${encodeURIComponent(subject)}&body=${encodeURIComponent(body)}`;
}
