import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import Home from "./page";
import catalog from "./portable.json";
import Download, { Selection } from "./components/Download";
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

  it("separates the sequential batch and offline invoice trial from live AI", () => {
    expect(html).toContain("one guest at a time");
    expect(html).toMatch(/50 forks.*25\.619.*33\.322/);
    expect(html).toMatch(/50 fresh boots.*7\.013.*117\.792/);
    expect(html).toContain("One run per method");
    expect(html).toContain("exclude builds, packaging and local input preparation");
    expect(html).toContain("Six synthetic invoices took seven forks");
    expect(html).toContain("No live inference");
    expect(html).toContain("/blob/0fd33b56d8fa9e7b29269d80d4e7f0ad9bad464d/docs/mixed-intel-2026-12-30/README.md");
    expect(html).toContain("/blob/d36e9192ae53418a59533cdcea0b3a76f9201ccc/docs/mixed-workloads.md");
    expect(html).toContain("/blob/fe6b1a7d38904e1fd4a95d948354be752022991b/docs/invoice-stages.md");
    expect(html).toContain("/docs/workload-roadmap.md");
    expect(html).toContain("/tools/demo/dynamic.md");
    expect(html).toContain("/tools/demo/local-oci.md");
    expect(html).toContain("/tools/private-console/README.md");
    expect(html).toContain("/docs/capture-2026-12-31/README.md");
    expect(html).toContain("no verified bundled remote client");
  });

  const linux = renderToStaticMarkup(<Selection platform="linux" />);
  it("starts neutral and keeps other platforms free of unrelated commands or assets", () => {
    const start = renderToStaticMarkup(<Download />);
    expect(start).toMatch(/<option[^>]*selected[^>]*>Choose a platform/);
    expect(start).toContain("README.md#quick-start-from-the-linux-download");
    expect(start.replace(/<noscript>.*?<\/noscript>/s, "")).not.toMatch(/releases|SBOM|nanovm local|<pre/);
    const panel = renderToStaticMarkup(<Selection platform="other" />);
    expect(panel).toContain("No executable download");
    expect(panel).toContain("View benchmark results");
    expect(panel).not.toMatch(/github|SBOM|<code|<pre|\.tar\.gz|\.zip/);
  });

  for (const target of Object.keys(catalog) as Array<keyof typeof catalog>) {
    it("offers only the matching simulation and checksum for " + target, () => {
      const markup = renderToStaticMarkup(<Selection platform={target} />);
      const windows = target.startsWith("windows");
      const name = "nanovm-demo-0.1.0-rc1-" + target;
      const file = name + (windows ? ".zip" : ".tar.gz");
      expect(markup).toContain("/releases/download/demo-v0.1.0-rc1/" + file + '"');
      expect(markup).toContain(file + ".sha256");
      expect(markup.match(/releases\/download/g)).toHaveLength(2);
      expect(markup).not.toMatch(/SBOM|spdx|nanovm local|releases\/tag|rust-nano-vm-0/);
      expect(html).toContain(name + ".spdx.json");
      expect(catalog[target]).toMatch(/^[0-9a-f]{64}$/);
      expect(markup).toContain(catalog[target]);
      expect(markup).toContain("Offline simulation");
      expect(markup).toContain(windows ? "nanovm-demo.exe doctor" : "./nanovm-demo doctor");
    });
  }

  it("offers manual choices and pins the KVM download, checksum, source and inventory", () => {
    const base = "/releases/download/v0.0.4-rc2/rust-nano-vm-0.0.4-rc2-x86_64-unknown-linux-gnu";
    for (const suffix of [".tar.gz", ".tar.gz.sha256", ".spdx.json"]) {
      expect(linux + html).toContain(base + suffix + '"');
    }
    expect(html).toContain("/tree/v0.0.4-rc2");
    expect(html.match(/<option /g)).toHaveLength(9);
    expect(html).toContain("Windows · ARM64");
    expect(html).toContain("macOS · Apple Silicon");
    expect(html).toContain("macOS · Intel");
    expect(html).toContain("Linux · ARM64");
  });

  it("leads with a pinned download and verifies it before extraction", () => {
    expect(html).toContain("Universal Workload");
    expect(html).toContain('id="quick-start"');
    expect(html).toContain("/releases/tag/v0.0.4-rc2");
    expect(linux).toContain("4beddae9f9b4b9a737b038d5d4bcd77534baca3b2d778575753bbafc7c65d7b6");
    const commands = ["curl --proto", "sha256sum -c -", "tar xzf", "SHA256SUMS",
      "./nanovm local doctor", "./nanovm local setup", "./nanovm local run"];
    const block = linux.match(/<pre[^>]*><code>([^<]+)<\/code><\/pre>/)?.[1] ?? "";
    expect(block).toContain("4beddae9f9b4b9a737b038d5d4bcd77534baca3b2d778575753bbafc7c65d7b6");
    let previous = -1;
    for (const command of commands) {
      const position = block.indexOf(command);
      expect(position).toBeGreaterThan(previous);
      previous = position;
    }
    expect(linux).toContain("docs/local-intel.md");
    expect(linux).toContain("docs/local.md#troubleshooting");
    expect(html.indexOf('id="quick-start"')).toBeLessThan(html.indexOf("docs/static-quickstart"));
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
