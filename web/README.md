# nanovm-web

Public site for [rust-nano-vm](https://github.com/ip888/rust-nano-vm) —
product overview and the public JVM Cold-Start Feasibility Assessment.

## Local development

Requires Node 20+.

```sh
cd web
npm install
npm run dev        # http://localhost:3000
npm run lint
npm test
npm run typecheck
```

The assessment form works without configuration by opening a prefilled email
to `support@nanovm.app`; sending that email completes submission. Copy
[`.env.example`](.env.example) to `.env.local` only when testing optional
webhook delivery. Webhook configuration is server-only; do not prefix secrets
with `NEXT_PUBLIC_`. See
[`docs/commercial-lead-automation.md`](../docs/commercial-lead-automation.md)
for the payload, provider-neutral receiver workflow, and exact environment
variables.

## Deployment

Fly.io. The root `Dockerfile.web` and `fly.toml` at the repo root
build a distroless-node runtime image from this directory. See
`.github/workflows/web-deploy.yml` for the auto-deploy pipeline that
runs on every merge to `main` touching `web/**`.

## Structure

```
web/
├── app/
│   ├── api/assessment/
│   │   └── route.ts            optional webhook intake
│   ├── components/
│   │   └── GitHubStats.tsx    live repo stats (ISR, 60 s)
│   ├── assessment/
│   │   ├── AssessmentLeadForm.tsx
│   │   ├── success/page.tsx
│   │   └── page.tsx           paid assessment scope and process
│   ├── lib/
│   │   └── assessment-lead.ts validation, limits, delivery
│   ├── globals.css            design tokens + Tailwind v4
│   ├── layout.tsx             root layout + metadata
│   └── page.tsx               landing page
├── public/
│   └── jvm-cold-start-feasibility-assessment.txt
├── package.json
├── next.config.ts             output: "standalone" for Fly deploy
├── postcss.config.js          @tailwindcss/postcss
└── tsconfig.json
```

The site intentionally describes measured prototype results rather than
universal compatibility, hosted SaaS, or production service guarantees.
