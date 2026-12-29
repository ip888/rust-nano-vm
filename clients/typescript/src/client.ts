/**
 * The {@link NanoVM} client talks to the control-plane REST API documented in
 * `docs/openapi.json`. It depends only on the platform `fetch` (Node 18+ and
 * modern browsers).
 */

import { parseError } from "./errors.js";
import type {
  CreateVmRequest,
  ExecRequest,
  ExecResponse,
  FileReadResponse,
  FileWriteResponse,
  ForkResponse,
  HealthResponse,
  IssueKeyResponse,
  KeyEntry,
  SandboxAction,
  SandboxResult,
  SnapshotDto,
  SnapshotListPage,
  StreamFrame,
  Template,
  UsageResponse,
  VmHandle,
  VmListEntry,
  VmListPage,
} from "./models.js";
import { parseSseStream } from "./sse.js";

export const USER_AGENT = "nanovm-typescript/0.0.1";

export interface NanoVMOptions {
  baseUrl: string;
  apiToken?: string;
  /** Override for tests. Defaults to `globalThis.fetch`. */
  fetch?: typeof fetch;
  /** Wait for response headers in ms. Defaults to 30,000. Zero disables the timer. */
  timeoutMs?: number;
  /** Extra headers applied to every request. Caller-provided keys win. */
  headers?: Record<string, string>;
}

interface RequestOptions {
  method: string;
  path: string;
  body?: unknown;
  query?: Record<string, string | number | undefined>;
  headers?: Record<string, string>;
  /** Overrides {@link NanoVMOptions.timeoutMs} for this call only. */
  timeoutMs?: number;
  /** Set to request a streaming response (no body parsing). */
  stream?: boolean;
  signal?: AbortSignal;
}

function buildUrl(baseUrl: string, path: string, query?: RequestOptions["query"]): string {
  const url = new URL(path, baseUrl.endsWith("/") ? baseUrl : `${baseUrl}/`);
  if (query) {
    for (const [k, v] of Object.entries(query)) {
      if (v === undefined) continue;
      url.searchParams.set(k, String(v));
    }
  }
  return url.toString();
}

function mergeSignals(a: AbortSignal | undefined, b: AbortSignal): AbortSignal {
  if (!a) return b;
  const controller = new AbortController();
  const abort = (): void => controller.abort();
  if (a.aborted) controller.abort();
  else a.addEventListener("abort", abort, { once: true });
  if (b.aborted) controller.abort();
  else b.addEventListener("abort", abort, { once: true });
  return controller.signal;
}

export class NanoVM {
  readonly #baseUrl: string;
  readonly #fetch: typeof fetch;
  readonly #defaultTimeoutMs: number;
  readonly #defaultHeaders: Record<string, string>;

  constructor(options: NanoVMOptions) {
    if (!options.baseUrl) throw new Error("baseUrl is required");
    // Canonicalise so joins behave the same whether callers pass a trailing slash or not.
    this.#baseUrl = options.baseUrl.replace(/\/+$/, "") + "/";
    this.#fetch = options.fetch ?? globalThis.fetch.bind(globalThis);
    this.#defaultTimeoutMs = options.timeoutMs ?? 30_000;
    const h: Record<string, string> = {
      "User-Agent": USER_AGENT,
      Accept: "application/json",
      ...options.headers,
    };
    if (options.apiToken) h["Authorization"] = `Bearer ${options.apiToken}`;
    this.#defaultHeaders = h;
  }

  // -------------------------------------------------------- internals

  async #request<T>(options: RequestOptions): Promise<T> {
    const response = await this.#rawFetch(options);
    if (!response.ok) throw await parseError(response);
    if (response.status === 204 || response.headers.get("content-length") === "0") {
      return undefined as T;
    }
    return (await response.json()) as T;
  }

  async #rawFetch(options: RequestOptions): Promise<Response> {
    const url = buildUrl(this.#baseUrl, options.path.replace(/^\//, ""), options.query);
    const timeoutMs = options.timeoutMs ?? this.#defaultTimeoutMs;
    const timeoutController = timeoutMs > 0 ? new AbortController() : null;
    const timer =
      timeoutController !== null
        ? setTimeout(() => timeoutController.abort(), timeoutMs)
        : null;
    const headers: Record<string, string> = { ...this.#defaultHeaders, ...options.headers };
    let body: BodyInit | undefined;
    if (options.body !== undefined) {
      body = JSON.stringify(options.body);
      headers["Content-Type"] = "application/json";
    }
    const signal = timeoutController
      ? mergeSignals(options.signal, timeoutController.signal)
      : options.signal;
    try {
      return await this.#fetch(url, {
        method: options.method,
        headers,
        body,
        signal,
      });
    } finally {
      if (timer !== null) clearTimeout(timer);
    }
  }

  // -------------------------------------------------------- health, usage, keys

  health(signal?: AbortSignal): Promise<HealthResponse> {
    return this.#request({ method: "GET", path: "v1/health", signal });
  }

  /**
   * Hit the unauthenticated `/healthz` liveness probe.
   *
   * The control plane serves `/healthz` *outside* the bearer-auth layer
   * (`crates/control-plane/src/routes.rs`) so load balancers can probe it
   * without a token. The SDK matches that contract: it does NOT send the
   * stored `Authorization` header here, which would otherwise expose the
   * bearer to any proxy / access-log pipeline that only ever sees probe
   * traffic.
   */
  async healthz(signal?: AbortSignal): Promise<boolean> {
    const url = buildUrl(this.#baseUrl, "healthz");
    const timeoutController =
      this.#defaultTimeoutMs > 0 ? new AbortController() : null;
    const timer =
      timeoutController !== null
        ? setTimeout(() => timeoutController.abort(), this.#defaultTimeoutMs)
        : null;
    const headers: Record<string, string> = { ...this.#defaultHeaders };
    delete headers["Authorization"];
    const mergedSignal = timeoutController
      ? mergeSignals(signal, timeoutController.signal)
      : signal;
    try {
      const r = await this.#fetch(url, {
        method: "GET",
        headers,
        signal: mergedSignal,
      });
      return r.ok;
    } finally {
      if (timer !== null) clearTimeout(timer);
    }
  }

  usage(signal?: AbortSignal): Promise<UsageResponse> {
    return this.#request({ method: "GET", path: "v1/usage", signal });
  }

  async listKeys(signal?: AbortSignal): Promise<KeyEntry[]> {
    const r = await this.#request<{ keys?: KeyEntry[] }>({
      method: "GET",
      path: "v1/keys",
      signal,
    });
    return r.keys ?? [];
  }

  issueKey(signal?: AbortSignal): Promise<IssueKeyResponse> {
    return this.#request({ method: "POST", path: "v1/keys", signal });
  }

  async revokeKey(id: string, signal?: AbortSignal): Promise<void> {
    await this.#request({ method: "DELETE", path: `v1/keys/${encodeURIComponent(id)}`, signal });
  }

  // -------------------------------------------------------- vms

  createVm(request: CreateVmRequest = {}, signal?: AbortSignal): Promise<VmHandle> {
    return this.#request({ method: "POST", path: "v1/vms", body: request, signal });
  }

  getVm(id: number, signal?: AbortSignal): Promise<VmHandle> {
    return this.#request({ method: "GET", path: `v1/vms/${id}`, signal });
  }

  listVms(
    options: { limit?: number; after?: number } = {},
    signal?: AbortSignal,
  ): Promise<VmListPage> {
    return this.#request({
      method: "GET",
      path: "v1/vms",
      query: { limit: options.limit, after: options.after },
      signal,
    });
  }

  async *iterVms(
    options: { pageSize?: number } = {},
    signal?: AbortSignal,
  ): AsyncGenerator<VmListEntry, void, void> {
    let after: number | undefined;
    for (;;) {
      const page: VmListPage = await this.listVms({ limit: options.pageSize, after }, signal);
      for (const v of page.vms) yield v;
      if (page.next === undefined) return;
      after = page.next;
    }
  }

  /** Start a VM. The control plane returns 204 No Content; call
   * {@link getVm} afterwards if you need the refreshed endpoints. */
  async startVm(id: number, signal?: AbortSignal): Promise<void> {
    await this.#request({ method: "POST", path: `v1/vms/${id}/start`, signal });
  }

  /** Stop a VM. The control plane returns 204 No Content. */
  async stopVm(id: number, signal?: AbortSignal): Promise<void> {
    await this.#request({ method: "POST", path: `v1/vms/${id}/stop`, signal });
  }

  async destroyVm(id: number, signal?: AbortSignal): Promise<void> {
    await this.#request({ method: "DELETE", path: `v1/vms/${id}`, signal });
  }

  execVm(id: number, request: ExecRequest, signal?: AbortSignal): Promise<ExecResponse> {
    return this.#request({
      method: "POST",
      path: `v1/vms/${id}/exec`,
      body: request,
      signal,
    });
  }

  async readFile(id: number, path: string, signal?: AbortSignal): Promise<FileReadResponse> {
    const r = await this.#request<{ content?: number[] }>({
      method: "GET",
      path: `v1/vms/${id}/files`,
      query: { path },
      signal,
    });
    return { content: Uint8Array.from(r.content ?? []) };
  }

  writeFile(
    id: number,
    path: string,
    content: Uint8Array | string,
    options: { mode?: number } = {},
    signal?: AbortSignal,
  ): Promise<FileWriteResponse> {
    const bytes =
      typeof content === "string" ? new TextEncoder().encode(content) : content;
    const body: Record<string, unknown> = { path, content: Array.from(bytes) };
    if (options.mode !== undefined) body["mode"] = options.mode;
    return this.#request({
      method: "POST",
      path: `v1/vms/${id}/files`,
      body,
      signal,
    });
  }

  /**
   * Stream stdout/stderr frames from a guest exec. Yields any number of
   * stdout/stderr frames followed by exactly one exit frame; the connection
   * is torn down when the iterator returns.
   */
  async *execStream(
    id: number,
    request: ExecRequest,
    signal?: AbortSignal,
  ): AsyncGenerator<StreamFrame, void, void> {
    const response = await this.#rawFetch({
      method: "POST",
      path: `v1/vms/${id}/exec/stream`,
      body: request,
      headers: { Accept: "text/event-stream" },
      timeoutMs: 0, // streaming is long-lived; the caller's signal is the timeout.
      signal,
    });
    if (!response.ok) throw await parseError(response);
    if (!response.body) throw new Error("exec/stream response has no body");
    yield* parseSseStream(response.body);
  }

  // -------------------------------------------------------- snapshots & forks

  snapshotVm(
    id: number,
    options: { to_dir?: string } = {},
    signal?: AbortSignal,
  ): Promise<SnapshotDto> {
    return this.#request({
      method: "POST",
      path: `v1/vms/${id}/snapshot`,
      body: options,
      signal,
    });
  }

  listSnapshots(
    options: { limit?: number; after?: number } = {},
    signal?: AbortSignal,
  ): Promise<SnapshotListPage> {
    return this.#request({
      method: "GET",
      path: "v1/snapshots",
      query: { limit: options.limit, after: options.after },
      signal,
    });
  }

  async deleteSnapshot(id: number, signal?: AbortSignal): Promise<void> {
    await this.#request({ method: "DELETE", path: `v1/snapshots/${id}`, signal });
  }

  restoreSnapshot(id: number, signal?: AbortSignal): Promise<VmHandle> {
    return this.#request({ method: "POST", path: `v1/snapshots/${id}/restore`, signal });
  }

  forkSnapshot(id: number, signal?: AbortSignal): Promise<ForkResponse> {
    return this.#request({ method: "POST", path: `v1/snapshots/${id}/fork`, signal });
  }

  /**
   * Run one test against a new fork and delete only that child on exit.
   * The optional signal controls acquisition. Cleanup must survive its cancellation.
   */
  async withForkedVm<T>(
    snapshotId: number,
    run: (fork: ForkResponse) => T | Promise<T>,
    signal?: AbortSignal,
  ): Promise<T> {
    const fork = await this.forkSnapshot(snapshotId, signal);
    const childId = fork.vm.id;
    let result: T;
    try {
      result = await run(fork);
    } catch (testError) {
      try {
        await this.destroyVm(childId);
      } catch (cleanupError) {
        throw new AggregateError([testError, cleanupError], "Test and fork cleanup failed");
      }
      throw testError;
    }
    await this.destroyVm(childId);
    return result;
  }

  // -------------------------------------------------------- templates

  /**
   * List the sandbox templates the caller's org can see.
   *
   * A template's `visibility` is either `public` (every org) or
   * `org` (owning org only). Unknown names and out-of-tenancy names
   * both resolve to `NotFoundError` from {@link getTemplate}.
   */
  async listTemplates(signal?: AbortSignal): Promise<Template[]> {
    const r = await this.#request<{ templates?: Template[] }>({
      method: "GET",
      path: "v1/templates",
      signal,
    });
    return r.templates ?? [];
  }

  getTemplate(name: string, signal?: AbortSignal): Promise<Template> {
    return this.#request({
      method: "GET",
      path: `v1/templates/${encodeURIComponent(name)}`,
      signal,
    });
  }

  // -------------------------------------------------------- sandbox/invoke

  /**
   * Fork from a snapshot, run the action, return the result. The target is
   * `action.snapshot` or, if unset, the server-side default
   * (`NANOVM_SANDBOX_SNAPSHOT_ID`). The host VM returns to a warm pool on
   * success for the next call.
   */
  sandboxInvoke(action: SandboxAction, signal?: AbortSignal): Promise<SandboxResult> {
    return this.#request({
      method: "POST",
      path: "v1/sandbox/invoke",
      body: action,
      signal,
    });
  }
}
