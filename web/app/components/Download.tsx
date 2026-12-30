"use client";

import { useState } from "react";
import QuickStart from "./QuickStart";
import styles from "../home.module.css";

const repo = "https://github.com/ip888/rust-nano-vm";
const version = "v0.0.4-rc2";
const source = repo + "/blob/" + version + "/";
const base = repo + "/releases/download/" + version + "/rust-nano-vm-0.0.4-rc2-x86_64-unknown-linux-gnu";
const digest = "4beddae9f9b4b9a737b038d5d4bcd77534baca3b2d778575753bbafc7c65d7b6";
const verified = repo + "/blob/f758b2436c2324f355b4d0e329ed9c2c876f18df/";
const local = verified + "docs/local.md";
const install = `(
  set -eu
  umask 077
  cd "$(mktemp -d "$HOME/nanovm.XXXXXXXX")"
  pkg=rust-nano-vm-0.0.4-rc2-x86_64-unknown-linux-gnu
  url=https://github.com/ip888/rust-nano-vm/releases/download/v0.0.4-rc2
  curl --proto '=https' --proto-redir '=https' -fLsS "$url/$pkg.tar.gz" -o bundle.tar.gz
  echo '4beddae9f9b4b9a737b038d5d4bcd77534baca3b2d778575753bbafc7c65d7b6  bundle.tar.gz' | sha256sum -c -
  tar xzf bundle.tar.gz
  cd "$pkg"
  pwd
  sha256sum --quiet --strict -c SHA256SUMS
  ./nanovm local doctor
  ./nanovm local setup
  ./nanovm local run
)`;


const platforms = {
  choose: "Choose a platform",
  linux: "Linux · x86-64 (Intel or AMD)",
  arm: "Linux · ARM64",
  apple: "macOS · Apple Silicon",
  intel: "macOS · Intel",
  windows: "Windows · x64",
  winarm: "Windows · ARM64",
  other: "Other or unsure",
};
type Platform = keyof typeof platforms;

export default function Download() {
  const [platform, choose] = useState<Platform>("choose");
  return (
    <>
      <p>Real NanoVM runs Linux x86-64 guests with KVM. Docker, WSL or a Linux VM
        alone cannot guarantee access to KVM.</p>
      <label className={styles.chooser}>
        Choose your operating system and processor
        <select value={platform} onChange={e => choose(e.target.value as Platform)}>
          {Object.entries(platforms).map(([id, label]) => <option key={id} value={id}>{label}</option>)}
        </select>
      </label>
      <p>Check your system information, About This Mac, or System → About on Windows.</p>
      <noscript>
        <p>The chooser needs JavaScript. Only Linux x86-64 with KVM has a verified runtime.
          See the <a href={verified + "README.md#quick-start-from-the-linux-download"}>Linux x86-64 KVM guide</a>.
          Other platforms have no executable download here yet.</p>
      </noscript>
      {platform !== "choose" && <Selection platform={platform} />}
    </>
  );
}

export function Selection({ platform }: { platform: Exclude<Platform, "choose"> }) {
  if (platform === "linux") return <Linux />;
  return (
    <div className={styles.notice} role="status">
      <strong>{platforms[platform]} · Not available yet</strong>
      <p>No executable download for this selection. The local runtime needs Linux x86-64
        with working KVM. Snapshots cannot move across CPU architectures.</p>
      <a href="#results">View benchmark results</a>
    </div>
  );
}

export function DeveloperResources() {
  return (
    <section aria-labelledby="developer-resources">
      <p className={styles.label}>Advanced</p>
      <h2 id="developer-resources">Developer resources</h2>
      <p>Runtime v0.0.4-rc2 prerelease. Only the Linux x86-64 archive includes the KVM runtime.
        The Linux ARM64 and Apple Silicon archives are developer tools for their respective
        systems. Neither provides a working KVM engine.</p>
      <nav aria-label="Developer downloads">
        <a href={repo + "/releases/tag/" + version}>Runtime asset catalog</a>
        <a href={repo + "/tree/" + version}>Runtime source</a>
        <a href={base + ".spdx.json"}>Linux x86-64 KVM SBOM</a>
      </nav>
    </section>
  );
}

function Linux() {
  return (
    <>
      <h3>Real NanoVM · Linux x86-64 KVM</h3>
      <p>Use a regular account on a <a href={source + "docs/kvm-host.md"}>KVM host</a> with
        read/write access to <code>/dev/kvm</code>, glibc 2.34+, libgcc, Bash, curl, tar,
        sha256sum and Python 3.11+ with lzma. Allow 2 GiB each of free RAM and disk.
        Use a writable home directory that permits executables. If the processor differs or doctor fails, stop here.</p>
      <div className={styles.actions}>
        <a href={base + ".tar.gz"}>Download Linux x86-64 KVM (.tar.gz, 10.6 MB)</a>
        <a href={base + ".tar.gz.sha256"}>Download checksum</a>
      </div>
      <p className={styles.digest}>{version} prerelease · SHA-256 <code>{digest}</code></p>
      <h3>1. Verify and extract</h3>
      <p>Place <code>rust-nano-vm-0.0.4-rc2-x86_64-unknown-linux-gnu.tar.gz</code> alone in a new private folder. In that folder run <code>umask 077</code> and
        compare <code>sha256sum *.tar.gz</code> with the value above. Stop on a mismatch.
        Run <code>tar -xzf *.tar.gz</code>, enter the extracted folder and
        run <code>sha256sum --quiet --strict -c SHA256SUMS</code>. Continue only on success.</p>
      <h3>2. Run the included Rust worker</h3>
      <p>Run <code>./nanovm local doctor</code>, <code>./nanovm local setup</code> and <code>./nanovm local run</code> in
        order. Setup downloads and verifies Debian BusyBox. No checkout, compiler or Docker required.</p>
      <p><strong>Prefer one paste?</strong> The block below does both steps for you, including the download.</p>
      <QuickStart commands={install} />
      <h3>3. Check the result and cleanup</h3>
      <p>Expect a fresh fork ID, <code>&quot;counter&quot;: 1</code> and <code>&quot;cleaned&quot;: true</code> with exit code 0.
        The guest and snapshot are gone. Keep the extracted bundle to reuse it or delete its folder.</p>
      <nav aria-label="Local session guides">
        <a href={local + "#reuse-a-snapshot"}>Run more workers</a>
        <a href={local + "#troubleshooting"}>Troubleshooting</a>
        <a href={verified + "docs/local-intel.md"}>Release test results</a>
      </nav>
    </>
  );
}
