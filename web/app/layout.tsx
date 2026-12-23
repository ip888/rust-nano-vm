import type { Metadata } from "next";
import "./globals.css";

export const metadata: Metadata = {
  title: {
    default: "nanovm — sub-second JVM cold-start for enterprise Java",
    template: "%s · nanovm",
  },
  description:
    "A paid feasibility assessment for JVM snapshot/restore and fork-many on Linux with KVM, grounded in reproducible Spring Boot prototype results.",
  metadataBase: new URL("https://nanovm.app"),
  alternates: {
    // Explicit canonical. metadataBase + openGraph.url already imply
    // this, but a declared alternates.canonical is the SEO-robust
    // belt-and-braces — the same deployment is also reachable at
    // nanovm-web.fly.dev and we never want THAT URL indexed. The
    // next.config.ts redirect catches browser hits; the canonical tag
    // tells search engines directly, which is what actually prevents
    // the duplicate from entering the index in the first place.
    canonical: "https://nanovm.app",
  },
  openGraph: {
    title: "nanovm — sub-second JVM cold-start for enterprise Java",
    description:
      "Assess KVM snapshot/restore and fork-many for a representative enterprise Java workload.",
    url: "https://nanovm.app",
    siteName: "nanovm",
    type: "website",
  },
  twitter: {
    card: "summary_large_image",
    title: "nanovm — sub-second JVM cold-start for enterprise Java",
    description:
      "Assess KVM snapshot/restore and fork-many for a representative enterprise Java workload.",
  },
  robots: { index: true, follow: true },
};

export default function RootLayout({
  children,
}: {
  children: React.ReactNode;
}) {
  return (
    <html lang="en">
      <body className="antialiased">{children}</body>
    </html>
  );
}
