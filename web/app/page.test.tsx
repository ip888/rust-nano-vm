import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import Home from "./page";
import { metadata } from "./layout";

vi.mock("./components/GitHubStats", () => ({ default: () => null }));

describe("Developer preview", () => {
  const html = renderToStaticMarkup(<Home />);
  it("keeps the evidence attached to its revision and timing boundaries", () => {
    expect(html).toContain("/commit/3e0748b45bbc833377da9fe3b513208aafc85334");
    expect(html).toContain("/docs/static-intel-2026-12-30.md");
    expect(html).toContain("/docs/intel-kvm-acceptance-2026-12-29.md");
    expect(html).toMatch(/20\.130.*78\.088.*94\.198/);
    expect(html).toMatch(/19\.816.*65\.634.*132\.078/);
    expect(html).toContain("internal worker only");
    expect(html).toContain("both start at the fork request");
    expect(html).toContain("Native processes started fastest");
  });

  it("leads with the local binary workflow", () => {
    expect(html).toContain("Universal Workload");
    expect(html.indexOf("docs/static-quickstart")).toBeLessThan(html.indexOf("docs/java-cold"));
    for (const lang of ["go", "rust"]) {
      expect(html).toContain(`tools/demo/static-demo.sh ${lang}`);
    }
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
