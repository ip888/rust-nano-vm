# Assessment automation: human-only external actions

The repository supplies the website intake and a provider-neutral receiver
pattern. It does not create external accounts, grant OAuth access, accept
terms, or incur charges on the user's behalf.

After merge, an account owner must decide and complete each applicable item:

- [ ] Create or select the n8n/Make/Zapier/custom receiver account.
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
- [ ] Set `ASSESSMENT_WEBHOOK_URL`, optional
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
production application data into the form.
