import type { Metadata } from "next";
import Link from "next/link";
import { parseExternalUrl } from "@/app/lib/assessment-lead";

export const dynamic = "force-dynamic";

export const metadata: Metadata = {
  title: "Assessment request accepted",
  robots: { index: false, follow: false },
};

export default function AssessmentSuccessPage() {
  const bookingUrl = parseExternalUrl(process.env.ASSESSMENT_BOOKING_URL, {
    allowLocalhost: process.env.NODE_ENV === "development",
  });

  return (
    <main className="mx-auto min-h-screen max-w-2xl px-6 py-24">
      <p className="mb-4 text-xs font-medium uppercase tracking-wider text-[var(--color-accent)]">
        Request accepted
      </p>
      <h1 className="mb-6 text-4xl font-semibold tracking-tight">
        Your assessment details were delivered
      </h1>
      <p className="leading-relaxed text-[var(--color-fg-dim)]">
        The automation receiver acknowledged your request. We will review the
        qualification details and contact you at the work email provided.
      </p>
      {bookingUrl ? (
        <a
          href={bookingUrl.toString()}
          target="_blank"
          rel="noreferrer"
          className="mt-8 inline-flex rounded-md bg-[var(--color-accent)] px-5 py-3 font-medium text-black"
        >
          Choose a qualification-call time
        </a>
      ) : (
        <p className="mt-8 text-sm text-[var(--color-fg-faint)]">
          Booking details will be included in the follow-up email.
        </p>
      )}
      <p className="mt-10">
        <Link
          href="/assessment"
          className="text-[var(--color-accent)] underline underline-offset-4"
        >
          Return to the assessment
        </Link>
      </p>
    </main>
  );
}
