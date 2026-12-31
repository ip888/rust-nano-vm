import type { Metadata } from "next";
import "./globals.css";

const title = "NanoVM — Universal Workload Acceleration";
const description =
  "Warm an application once and restore isolated microVMs for CI. Try Go, Rust, Java, Python and Node.js examples on self-hosted Linux KVM. Developer preview.";

export const metadata: Metadata = {
  title: { default: title, template: "%s · NanoVM" },
  description,
  metadataBase: new URL("https://nanovm.app"),
  alternates: { canonical: "https://nanovm.app" },
  openGraph: {
    title,
    description,
    url: "https://nanovm.app",
    siteName: "NanoVM",
    type: "website",
  },
  twitter: { card: "summary", title, description },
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
