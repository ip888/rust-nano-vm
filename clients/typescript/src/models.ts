/**
 * Request and response types mirroring `docs/openapi.json`.
 *
 * Kept as plain interfaces (not classes) so they are structurally compatible
 * with any JSON source and carry zero runtime cost. All optional fields are
 * typed `?: T | undefined` so an older server that omits a new field does not
 * break a newer client.
 */

export type VmState = "created" | "running" | "stopped";
export type NetBackend = "mock" | "smoltcp";
export type EnvPair = readonly [string, string];

export interface PortForward {
  guest_port: number;
  /** Defaults to `127.0.0.1`. */
  host_address?: string;
  /** `0` lets the kernel pick a free port. */
  host_port?: number;
}

export interface CreateVmRequest {
  vcpus?: number;
  memory_mib?: number;
  kernel?: string;
  rootfs?: string;
  cmdline?: string;
  snapshot_dir?: string;
  vsock_cid?: number;
  net_backend?: NetBackend;
  port_forwards?: PortForward[];
  /**
   * For either initramfs kind, omit `kernel`, `rootfs`, `cmdline` and
   * `snapshot_dir`. The server selects the boot files. A viewer receives
   * `AuthError` (403) before template lookup. Capacity and budget checks
   * also precede lookup. Unknown and inaccessible names both resolve to
   * `NotFoundError` (404) at lookup.
   */
  template?: string;
}

export type TemplateVisibility = "public" | "org";
export type RootfsKind = "block" | "initramfs" | "initramfs+fork-hook";

/** One entry of the control-plane template registry. */
export interface Template {
  name: string;
  description: string;
  visibility: TemplateVisibility;
  /** Absent on servers predating the v2 registry. */
  rootfs_kind?: RootfsKind;
  kernel: string;
  rootfs: string;
  cmdline: string;
  default_vcpus?: number;
  default_memory_mib?: number;
  base_snapshot_id?: number;
  labels?: Record<string, string>;
}

export interface VmEndpoint {
  guest_port: number;
  host_address: string;
  host_port: number;
}

export interface VmHandle {
  id: number;
  display: string;
  state: VmState;
  endpoints: VmEndpoint[];
}

export interface VmListEntry {
  id: number;
  display: string;
  state: VmState;
  vcpus?: number;
  memory_mib?: number;
  kernel_cmdline?: string;
  snapshot_dir?: string;
}

export interface VmListPage {
  vms: VmListEntry[];
  /** Cursor for the next page. Pass as `after`. */
  next?: number;
}

export interface ExecRequest {
  program: string;
  args?: string[];
  env?: EnvPair[];
  cwd?: string;
  timeout_ms?: number;
}

export interface ExecResponse {
  stdout: string;
  stderr: string;
  duration_ms: number;
  exit_code?: number;
  signal?: number;
}

export interface FileReadResponse {
  /** Raw file bytes. On the wire this is a JSON array of 0..=255 ints; the
   * SDK rehydrates it as a `Uint8Array`. */
  content: Uint8Array;
}

export interface FileWriteResponse {
  bytes: number;
}

export interface SnapshotDto {
  id: number;
  display: string;
  dir?: string;
}

export interface SnapshotListEntry {
  id: number;
  display: string;
  memory_bytes?: number;
  vcpu_count?: number;
  page_size?: number;
  kernel_cmdline?: string;
}

export interface SnapshotListPage {
  snapshots: SnapshotListEntry[];
  next?: number;
}

export interface ForkResponse {
  vm: VmHandle;
  fork_ms: number;
  fork_count: number;
  fork_total_ms: number;
}

export interface HealthResponse {
  ok: boolean;
  backend: string;
  version: string;
  uptime_secs: number;
  started_at: string;
}

export interface UsageResponse {
  token: string;
  fork_count: number;
  fork_total_ms: number;
}

export interface KeyEntry {
  id: string;
  org: string;
  created_at: string;
}

/** The `token` is returned ONCE at issue time; persist it immediately. */
export interface IssueKeyResponse {
  token: string;
  id: string;
  org: string;
  created_at: string;
}

// ---------------------------------------------------------------- sandbox/invoke

export type SandboxAction =
  | {
      action: "execute_python";
      code: string;
      snapshot?: number;
      timeout_ms?: number;
    }
  | {
      action: "execute_shell";
      command: string;
      snapshot?: number;
      timeout_ms?: number;
    }
  | {
      action: "read_file";
      path: string;
      snapshot?: number;
    }
  | {
      action: "write_file";
      path: string;
      content: string;
      mode?: number;
      snapshot?: number;
    }
  | {
      action: "list_files";
      path: string;
      snapshot?: number;
    };

export interface SandboxResult {
  stdout: string;
  stderr: string;
  /** POSIX-shell convention: signal-killed processes report 128 + signal. */
  exit_code: number;
  duration_ms: number;
  /** `true` on cold restore, `false` on a warm-pool hit. */
  cold_start: boolean;
}

// ---------------------------------------------------------------- SSE frames

export interface StdoutFrame {
  kind: "stdout";
  data: Uint8Array;
}

export interface StderrFrame {
  kind: "stderr";
  data: Uint8Array;
}

export interface ExitFrame {
  kind: "exit";
  exit_code: number | null;
  signal: number | null;
  duration_ms: number;
}

export type StreamFrame = StdoutFrame | StderrFrame | ExitFrame;
