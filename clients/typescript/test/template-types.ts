import type { RootfsKind, Template } from "../src/index.js";

const modes: RootfsKind[] = ["block", "initramfs", "initramfs+fork-hook"];

export const templates: Template[] = modes.map((rootfs_kind): Template => ({
  name: "demo",
  description: "",
  visibility: "org",
  kernel: "kernel",
  rootfs: "rootfs",
  rootfs_kind,
  cmdline: "",
}));
