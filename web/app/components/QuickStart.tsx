"use client";

import { useState } from "react";
import styles from "../home.module.css";

export default function QuickStart({ commands }: { commands: string }) {
  const [message, setMessage] = useState("");

  async function copy() {
    try {
      await navigator.clipboard.writeText(commands);
      setMessage("Copied");
    } catch {
      setMessage("Select the commands below to copy them manually.");
    }
  }

  return (
    <div className={styles.install}>
      <div>
        <button type="button" onClick={copy}>Copy commands</button>
        <span role="status">{message}</span>
      </div>
      <pre className={styles.commands}><code>{commands}</code></pre>
    </div>
  );
}
