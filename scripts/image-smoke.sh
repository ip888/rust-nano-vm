#!/usr/bin/env bash
# Smoke-test the production KVM image with the same hardening the Helm chart
# applies: non-root uid, read-only root filesystem, writable state volume only.
# Usage: scripts/image-smoke.sh [image]   (default nanovm-kvm:smoke)
set -euo pipefail

IMAGE="${1:-nanovm-kvm:smoke}"
PORT="${SMOKE_PORT:-18080}"
NAME="nanovm-smoke-$$"
STATE="$(mktemp -d)"
chmod 777 "$STATE"
trap 'docker rm -f "$NAME" >/dev/null 2>&1 || true; docker run --rm -v "$STATE:/s" --entrypoint /busybox/rm "$IMAGE" -rf /s/audit /s/tokens.json /s/recovery.json >/dev/null 2>&1 || true; rm -rf "$STATE"' EXIT
fail() { echo "image-smoke: FAIL: $*" >&2; docker logs "$NAME" 2>&1 | tail -20 >&2 || true; exit 1; }

run() {
    docker run -d --name "$NAME" --user 65532:65532 --read-only \
        --cap-drop ALL --security-opt no-new-privileges \
        --tmpfs /tmp -v "$STATE:/var/lib/nanovm" -p "127.0.0.1:$PORT:8080" \
        -e NANOVM_API_TOKENS=smoke:secret \
        -e NANOVM_CONTROL_PLANE_ADDR=0.0.0.0:8080 \
        -e NANOVM_AUDIT_LOG=/var/lib/nanovm/audit/audit.jsonl \
        -e NANOVM_TOKEN_STORE_PATH=/var/lib/nanovm/tokens.json \
        -e NANOVM_RECOVERY_STATE_PATH=/var/lib/nanovm/recovery.json \
        "$@" "$IMAGE" >/dev/null
}
wait_for() {
    for _ in $(seq 1 30); do
        [[ "$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$PORT$1" || true)" == "$2" ]] && return 0
        sleep 1
    done
    return 1
}

echo "== default (mock) image is live and ready =="
run
wait_for /healthz 200 || fail "/healthz never returned 200"
wait_for /readyz 200 || fail "/readyz never returned 200"
[[ "$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$PORT/v1/health")" == 401 ]] \
    || fail "/v1/health must require auth"
curl -sf -H 'Authorization: Bearer secret' "http://127.0.0.1:$PORT/v1/health" | grep -q '"ok"' \
    || fail "/v1/health with token failed"
curl -sf -X POST -H 'Authorization: Bearer secret' -H 'Content-Type: application/json' \
    -d '{}' "http://127.0.0.1:$PORT/v1/vms" >/dev/null || fail "POST /v1/vms failed"
sleep 1
[[ -s "$STATE/audit/audit.jsonl" ]] || fail "no audit record written to the state volume"

echo "== restart keeps the state volume =="
docker restart "$NAME" >/dev/null
wait_for /readyz 200 || fail "not ready after restart"
[[ -d "$STATE/audit" ]] || fail "state lost across restart"
docker rm -f "$NAME" >/dev/null

echo "== fleet opt-in fails fast when prerequisites are missing =="
run -e NANOVM_BACKEND=fleet -e NANOVM_FLEET_JAILER_BINARY=/nonexistent/jailer
sleep 3
[[ "$(docker inspect -f '{{.State.Running}}' "$NAME")" == "false" ]] \
    || fail "fleet with a missing jailer must exit, not serve"
docker rm -f "$NAME" >/dev/null

echo "== unwritable state dir fails fast =="
run -e NANOVM_AUDIT_LOG=/proc/nope/audit.jsonl
sleep 3
[[ "$(docker inspect -f '{{.State.Running}}' "$NAME")" == "false" ]] \
    || fail "unwritable audit dir must make startup fail"

echo "image smoke passed"
