# Assessment lead automation

The assessment form always collects the same bounded qualification fields.
When `ASSESSMENT_WEBHOOK_URL` is unset, it opens a prefilled email to
`support@nanovm.app` in the visitor's default mail client. The visitor must
review and send that email to complete submission. No webhook, automation
product, CRM, or calendar integration is required.

When `ASSESSMENT_WEBHOOK_URL` is configured, the form posts the structured
qualification data to `POST /api/assessment` instead. This receiver mode is
optional and can use a custom endpoint or an operator-selected automation
product.

## Server configuration

These are runtime server values. None may be exposed with a `NEXT_PUBLIC_`
prefix.

| Variable | Required | Purpose |
| --- | --- | --- |
| `ASSESSMENT_WEBHOOK_URL` | No | Optional absolute receiver URL. HTTPS is required outside development; `http://localhost` and loopback HTTP are accepted by `next dev`. When unset, the form uses email intake. |
| `ASSESSMENT_WEBHOOK_TOKEN` | Receiver-dependent | Optional bearer token. Store it as a secret and configure the receiver to verify it. |
| `ASSESSMENT_WEBHOOK_TIMEOUT_MS` | No | Receiver timeout. Defaults to `8000`; accepted values are 1000-20000 milliseconds. |
| `ASSESSMENT_BOOKING_URL` | No | Public HTTPS calendar/booking URL shown after success. No provider is hard-coded. |

Only if an operator wants webhook delivery, configure it for the Fly app:

```sh
fly secrets set \
  ASSESSMENT_WEBHOOK_URL='https://receiver.example/webhook/assessment' \
  ASSESSMENT_WEBHOOK_TOKEN='replace-with-receiver-secret' \
  -a nanovm-web
fly secrets set \
  ASSESSMENT_BOOKING_URL='https://calendar.example/qualification' \
  -a nanovm-web
```

The app intentionally fails closed when a configured webhook is unavailable
or rejects the request. A visitor sees an error, not the success page.
With no configured webhook, the site does not post to the API or show a
success page; it clearly tells the visitor to send the generated email.

## Webhook contract

The receiver gets one JSON document:

```json
{
  "event": "assessment.lead",
  "requestId": "8ed0f53a-4ec7-4d7e-bc9c-ea8c0f65d39d",
  "submittedAt": "2026-12-02T12:00:00.000Z",
  "source": "https://nanovm.app/assessment",
  "lead": {
    "fullName": "Ada Lovelace",
    "workEmail": "ada@example.com",
    "company": "Analytical Engines",
    "role": "Platform lead",
    "workload": "spring-boot",
    "currentColdStart": "12 seconds p50",
    "environment": "Linux x86_64, Java 21, KVM available",
    "readiness": "GET /actuator/health",
    "successCriteria": "Measured p50 ready time below one second.",
    "notes": "",
    "optIn": true,
    "website": ""
  }
}
```

Return any 2xx response only after durable acceptance (for example, after
queueing or writing the lead record). Return a 4xx/5xx otherwise. Do not
return lead or CRM details in the response; the website does not persist
them. Deduplicate with `requestId`.

## Optional reusable receiver workflow

For operators who opt into webhook delivery, import or translate
[`examples/commercial-lead-automation/assessment-receiver.yaml`](../examples/commercial-lead-automation/assessment-receiver.yaml)
into the chosen automation product. The sequence is deliberately
provider-neutral:

1. **Authenticate and validate** the webhook token, request body, and event.
2. **Acknowledge email** to the work email: confirm receipt, explain that
   qualification is not a service commitment, and include the public
   booking URL if one is configured.
3. **Create CRM row/task** with the normalized fields and `requestId`. The
   CRM write is the source of truth for deduplication and follow-up.
4. **Booking handoff** by adding the work email and CRM record identifier to
   a booking/calendar workflow. Do not assume or hard-code Calendly,
   Cal.com, or any other provider.
5. **Owner reminder** when the lead is unreviewed after the configured
   business-hours SLA. Route through the automation product, CRM task, or
   owner group selected by the operator.
6. **Durably acknowledge** the website only after steps 1 and 3 succeed, then
   complete email/reminder retries in the receiver's queue.

Configure idempotent CRM writes, exponential retries for transient
provider errors, a dead-letter queue, and an owner-visible failure alert.
The public endpoint does not store retries. These automation steps are not
part of the email-first intake requirement.

## Intake boundaries

- No file, source-code, binary, archive, or free-form artifact upload is
  accepted.
- Unknown JSON fields are rejected.
- A honeypot, a 12 KiB body cap, and a coarse five-request/fifteen-minute
  per-IP limit reduce abuse. Fly's `fly-client-ip` is the only trusted
  forwarded-IP header; other forwarded headers are ignored.
- The rate limiter is intentionally coarse and in-memory per web process.
  Add an edge/shared rate-limit control before changing the product to a
  larger anonymous intake surface.
- Do not put leads, webhook failures, or receiver response bodies in
  application logs.
- Do not automate mass LinkedIn, Upwork, or Clutch posting. Manual
  participation must follow each platform's current terms, rate limits,
  privacy rules, and commercial requirements.

See [EXTERNAL-ACTIONS.md](EXTERNAL-ACTIONS.md) for the account and policy
steps that must remain under direct human control.
