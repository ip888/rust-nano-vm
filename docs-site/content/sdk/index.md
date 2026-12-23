# SDKs and API

Everything rust-nano-vm exposes to callers goes through the control
plane's HTTP API, specified in
[`docs/openapi.json`](https://github.com/ip888/Rust-nano-vm/blob/main/docs/openapi.json).
The CLI, the Java SDK and the Testcontainers driver all drive the same
routes.

| Client | Audience | Reference |
|---|---|---|
| `nanovm` CLI | Developers, operators, scripts | [CLI](cli.md) |
| HTTP / OpenAPI | Anyone building against the control plane | [HTTP API](http-api.md) |
| Java SDK | JVM applications and tests | [Java SDK](java.md) |
| Testcontainers driver | JUnit integration tests | [Testcontainers](testcontainers.md) |

There is no gRPC service today. The Java SDK intentionally follows the
REST OpenAPI and the Rust route contract instead of defining an
unsupported server protocol.

## Authentication

Every `/v1/*` route requires a `Bearer` token. The control plane
refuses to start without `NANOVM_API_TOKENS` unless the operator sets
`NANOVM_ALLOW_ANONYMOUS=1` — the latter is intended for local dev
and the embedded test harness, never a reachable network. The token
is sent only to the configured base URL. The CLI reads it from
`--token` or `$NANOVM_TOKEN`; the Java SDK reads it from
`apiToken()` or `apiTokenFromEnvironment()`.

## Versioning

All route paths are under `/v1`. Breaking changes land under a new
major prefix (`/v2`) and are called out in release notes. The Java SDK
and Testcontainers driver are published alongside the control-plane
tag they match (`v0.0.3` at the time of writing).
