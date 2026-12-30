"use client";

import { useState } from "react";
import QuickStart from "./QuickStart";
import styles from "../home.module.css";

const repo = "https://github.com/ip888/rust-nano-vm";
const version = "v0.0.4-rc2";
const source = repo + "/blob/" + version + "/";
const base = repo + "/releases/download/" + version + "/rust-nano-vm-0.0.4-rc2-x86_64-unknown-linux-gnu";
const digest = "4beddae9f9b4b9a737b038d5d4bcd77534baca3b2d778575753bbafc7c65d7b6";
const local = repo + "/blob/main/docs/local.md";

const platforms = {
  linux: "Linux · x86-64 (Intel or AMD)",
  arm: "Linux · ARM64",
  apple: "macOS · Apple Silicon",
  intel: "macOS · Intel",
  windows: "Windows · x64",
  winarm: "Windows · ARM64",
  other: "Other or unsure",
};
type Platform = keyof typeof platforms;

export default function Download({ commands }: { commands: string }) {
  const [platform, choose] = useState<Platform>("linux");
  return (
    <>
      <label className={styles.chooser}>
        Choose your operating system and processor
        <select value={platform} onChange={e => choose(e.target.value as Platform)}>
          {Object.entries(platforms).map(([id, label]) => <option key={id} value={id}>{label}</option>)}
        </select>
      </label>
      <p>Choose manually. Check <code>uname -sm</code> on Linux, About This Mac on macOS
        or System → About → System type on Windows.</p>
      <noscript>For other platforms see the <a href="#results">example results</a>.
        Only the Linux x86-64 bundle below runs local KVM.</noscript>
      {platform === "linux" ? <Linux commands={commands} /> : (
        <div className={styles.notice} role="status">
          <strong>{platforms[platform]} · No verified local KVM bundle</strong>
          <p>{platform === "arm" || platform === "apple"
            ? "The ARM64 developer archive contains a CLI and control plane only."
            : "The current KVM runtime requires Linux x86-64."} A Linux VM or Docker alone
            does not guarantee access to KVM.</p>
          <p>Try the <a href="#results">worked examples</a> or use a Linux x86-64 machine
            with <a href={source + "docs/kvm-host.md"}>KVM access</a> and select Linux x86-64 above.
            Run the commands on that machine. Snapshots cannot move between CPU architectures.</p>
        </div>
      )}
      <nav aria-label="Developer downloads">
        <a href={repo + "/releases/tag/" + version}>All {version} prerelease assets</a>
        <a href={repo + "/tree/" + version}>Source code</a>
        <a href={base + ".spdx.json"}>Linux x86-64 SBOM</a>
      </nav>
    </>
  );
}

function Linux({ commands }: { commands: string }) {
  return (
    <>
      <h3>Linux x86-64 · Real KVM Quick Start</h3>
      <p>Use a regular account on a <a href={source + "docs/kvm-host.md"}>KVM host</a> with
        read/write access to <code>/dev/kvm</code>, glibc 2.34+, libgcc, Bash, curl, tar,
        sha256sum and Python 3.11+ with lzma. Allow 2 GiB each of free RAM and disk.
        Use a writable home directory that permits executables.</p>
      <div className={styles.actions}>
        <a href={base + ".tar.gz"}>Download Linux x86-64 KVM (.tar.gz, 10.6 MB)</a>
        <a href={base + ".tar.gz.sha256"}>Download checksum</a>
      </div>
      <p className={styles.digest}>{version} prerelease · SHA-256 <code>{digest}</code></p>
      <h3>1. Verify and extract</h3>
      <p>Place the archive alone in a new private folder. In that folder run <code>umask 077</code> and
        compare <code>sha256sum *.tar.gz</code> with the value above. Stop on a mismatch.
        Run <code>tar -xzf *.tar.gz</code>, enter the extracted folder and
        run <code>sha256sum --quiet --strict -c SHA256SUMS</code>. Continue only on success.</p>
      <h3>2. Run the included Rust worker</h3>
      <p>Run <code>./nanovm local doctor</code>, <code>./nanovm local setup</code> and <code>./nanovm local run</code> in
        order. Setup downloads and verifies Debian BusyBox. No checkout, compiler or Docker required.</p>
      <p><strong>Prefer one paste?</strong> The block below does both steps for you, including the download.</p>
      <QuickStart commands={commands} />
      <h3>3. Check the result and cleanup</h3>
      <p>Expect a fresh fork ID, <code>&quot;counter&quot;: 1</code> and <code>&quot;cleaned&quot;: true</code> with exit code 0.
        The guest and snapshot are gone. Keep the extracted bundle to reuse it or delete its folder.</p>
      <nav aria-label="Local session guides">
        <a href={local + "#reuse-a-snapshot"}>Run more workers</a>
        <a href={local + "#troubleshooting"}>Troubleshooting</a>
        <a href={repo + "/blob/main/docs/local-intel.md"}>Release test results</a>
      </nav>
    </>
  );
}
