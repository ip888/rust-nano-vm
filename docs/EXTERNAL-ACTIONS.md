# Assessment automation: human-only external actions

The repository supplies an email-first website intake and an optional
provider-neutral webhook receiver pattern. The email path needs no Make,
Notion, Cal.com, CRM, or other external automation account. The repository
does not create external accounts, grant OAuth access, accept terms, or incur
charges on the user's behalf.

Email-first intake requires only that an owner monitor
`support@nanovm.app`, respond to sent requests, and apply the organization's
normal retention and data-correction process. The following items apply only
if the owner intentionally enables optional webhook/automation delivery:

- [ ] Create or select an automation or custom receiver account.
- [ ] Review the provider's terms, data-processing agreement, retention,
  residency, subprocessor, and abuse policies.
- [ ] Create the inbound webhook and configure its access control. Rotate the
  bearer token if it is exposed.
- [ ] Decide which CRM (or no CRM) will hold leads. Create the account,
  object/table schema, owner, follow-up task, and deduplication field for
  `requestId`.
- [ ] Complete CRM OAuth or API-key authorization in the automation
  provider's credential manager. Do not put credentials in this repository.
- [ ] Configure an acknowledgement sender/domain. Complete SPF, DKIM, DMARC,
  template approval, unsubscribe handling where applicable, and test an
  actual message.
- [ ] Select the public booking/calendar provider. Review its terms and
  privacy controls, authorize the calendar account, and set availability.
- [ ] Set `ASSESSMENT_BOOKING_URL` to the resulting public booking URL.
- [ ] Optionally set `ASSESSMENT_WEBHOOK_URL`,
  `ASSESSMENT_WEBHOOK_TOKEN`, and optional
  `ASSESSMENT_WEBHOOK_TIMEOUT_MS` in Fly secrets/config.
- [ ] Confirm the acknowledgement and booking links do not expose private
  calendars, CRM data, or meeting metadata.
- [ ] Decide the unreviewed-lead reminder SLA and owner rotation, then enable
  the owner reminder and failure alert in the receiver.
- [ ] Establish retention/deletion periods and a path for contact-data
  correction or deletion requests.
- [ ] If the paid assessment is offered commercially, have the responsible
  owner configure contract, tax, invoicing/refund, and payment-provider
  terms. No checkout or charge is implemented here.
- [ ] Submit a real test lead, verify the CRM row/task, acknowledgement
  email, booking handoff, owner reminder, webhook rejection, and timeout
  path, then remove the test lead.
- [ ] For any LinkedIn, Upwork, or Clutch activity, personally review the
  current terms and account permissions. This repository does not perform
  mass posting, credential automation, CAPTCHA solving, impersonation, or
  terms bypass.

Verification command for the deployed endpoint:

```sh
curl -i https://nanovm.app/api/assessment \
  -H 'content-type: application/json' \
  --data '{"fullName":"Deployment Test", ...}'
```

Use a purpose-built test receiver first; do not paste real secrets or
production application data into the form. This command verifies optional
webhook mode; without a configured webhook, test the public form and confirm
that its generated email reaches `support@nanovm.app` after the user sends it.
