# HTTP API

The control plane (`crates/control-plane`, axum) exposes a REST API
under `/v1/*`. The authoritative specification is the OpenAPI document
the server itself serves at `/openapi.json`; the same file is also
checked into the repo as
[`docs/openapi.json`](https://github.com/ip888/Rust-nano-vm/blob/main/docs/openapi.json).

## Health and metadata

- `GET /healthz` — liveness, no auth.
- `GET /v1/health` — detailed health, backend label and uptime.
- `GET /openapi.json` — the live OpenAPI document.
- `GET /v1/usage` — per-tenant usage counters.

## VMs

- `GET /v1/vms`
- `POST /v1/vms` — create a VM; body is a `CreateVmRequest`.
- `GET /v1/vms/{id}` — inspect.
- `POST /v1/vms/{id}/start`
- `POST /v1/vms/{id}/stop`
- `POST /v1/vms/{id}/snapshot` — take a snapshot; returns a
  `snap-<id>`.
- `POST /v1/vms/{id}/exec` — run a command.
- `GET /v1/vms/{id}/exec/stream` — streaming exec.
- `GET|PUT /v1/vms/{id}/files` — copy files in or out.
- `ANY /v1/vms/{id}/ports/{port}/{path}` — reverse-proxy into a
  guest-exposed port.

## Snapshots

- `GET /v1/snapshots`
- `GET /v1/snapshots/{id}`
- `POST /v1/snapshots/{id}/fork`
- `POST /v1/snapshots/{id}/restore`

## Agent SDK surface

- `POST /v1/sandbox/invoke` — the agent-sandbox-proto JSON-RPC entry
  point.

## Keys

- `GET /v1/keys`
- `POST /v1/keys`
- `GET|DELETE /v1/keys/{id}`

## Example

```sh
curl -sS http://127.0.0.1:8080/v1/vms \
  -H "Authorization: Bearer $NANOVM_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"memoryMib":256,"vcpus":1}'
```

Generate a client in any language from the OpenAPI document. The
in-tree [Java SDK](java.md) and [Testcontainers driver](testcontainers.md)
are both built against the same spec.
