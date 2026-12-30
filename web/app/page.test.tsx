import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import Home from "./page";
import { metadata } from "./layout";

vi.mock("./components/GitHubStats", () => ({ default: () => null }));

describe("Developer preview", () => {
  const html = renderToStaticMarkup(<Home />);
  it("keeps the evidence attached to its revision and timing boundaries", () => {
    expect(html).toContain("/commit/f0bdf7aacc8ab103d5966285e988658472c5d613");
    expect(html).toContain("/docs/intel-kvm-acceptance-2026-12-29.md");
    expect(html).toContain("worker spans exclude HTTP probes");
    expect(html).toMatch(/4\.661877.*0\.490066.*0\.113473/);
    expect(html).toContain("cumulative seconds");
    expect(html).toContain("Memory pressure");
    expect(html).toContain("before client correction");
  });

  it("points readers to the supported examples and canonical site", () => {
    expect(metadata.alternates?.canonical).toBe("https://nanovm.app");
    expect(html).toContain("/docs/java-cold-start-quickstart.md");
    expect(html).toContain("/docs/static-quickstart.md");
    expect(html).toContain("/docs/workload-boundaries.md");
    expect(html).toContain("static Linux amd64");
    expect(html).toContain("/tools/demo/README.md#node-22-reference");
    expect(html).toContain("/tools/demo/junit.md");
    expect(html).toContain('href="/assessment"');
    expect(html + JSON.stringify(metadata)).not.toMatch(/sub-second|3\.37 ms|pages\.dev/i);
  });
});
