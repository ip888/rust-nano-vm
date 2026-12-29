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

// Existing callers must be able to construct a public template without a mode.
export const legacy: Template = {
  name: "legacy",
  description: "",
  visibility: "public",
  kernel: "kernel",
  rootfs: "rootfs",
  cmdline: "",
};

// Widening Template.visibility to include the obsolete private value must fail.
export function visibility(template: Template): "public" | "org" {
  return template.visibility;
}
