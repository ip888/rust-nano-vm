#!/usr/bin/env bash
# Build the headless-Chromium sandbox rootfs. Same shape as the
# Node and Python build scripts.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
readonly HERE
ROOT="$(cd "${HERE}/../.." && pwd)"
readonly ROOT
readonly CACHE="${HERE}/cache"
readonly IMAGE_TAG="${IMAGE_TAG:-nanovm-headless-chrome-rootfs:dev}"
readonly DOCKER_BIN="${DOCKER_BIN:-docker}"
# Chromium + libLLVM push the rootfs past 500 MiB uncompressed;
# default to 1024 MiB so `mkfs.ext4 -d` has room for metadata too.
readonly ROOTFS_MB="${ROOTFS_MB:-1024}"
readonly TARGET_PLATFORM="${TARGET_PLATFORM:-linux/amd64}"

mkdir -p "${CACHE}"

echo "==> docker build (${TARGET_PLATFORM})"
"${DOCKER_BIN}" buildx build \
    --platform "${TARGET_PLATFORM}" \
    --load \
    -f "${HERE}/Dockerfile" \
    -t "${IMAGE_TAG}" \
    "${ROOT}"

echo "==> smoke-test: chromium --version"
"${DOCKER_BIN}" run --rm "${IMAGE_TAG}" chromium --version

# `chromium --headless --dump-dom <page>` is the smoke test that
# matters for buyer workflows; Chromium's own sandbox refuses to
# run as root without `--no-sandbox`, so pass it here. In the
# microVM the kernel namespaces already isolate the guest, so
# running Chromium without its own user-namespace sandbox is fine.
echo "==> smoke-test: chromium --headless dumps a local DOM"
cat > "${CACHE}/smoke.html" <<'HTML'
<!doctype html><html><head><title>smoke</title></head>
<body><h1 id="h">nanovm-chrome ok</h1></body></html>
HTML
"${DOCKER_BIN}" run --rm \
    -v "${CACHE}:/smoke:ro" \
    "${IMAGE_TAG}" \
    chromium --headless --no-sandbox --disable-gpu --dump-dom file:///smoke/smoke.html \
    | grep -q 'nanovm-chrome ok'
echo "   chromium --headless dumps DOM: ok"

echo "==> docker export"
container_id=$("${DOCKER_BIN}" create "${IMAGE_TAG}")
trap '${DOCKER_BIN} rm -f "${container_id}" >/dev/null 2>&1 || true' EXIT
"${DOCKER_BIN}" export "${container_id}" -o "${CACHE}/image.tar"
sha256sum "${CACHE}/image.tar" | awk '{print $1}' > "${CACHE}/image.sha256"
echo "   image.tar sha256: $(cat "${CACHE}/image.sha256")"

if [[ "${SKIP_EXT4:-0}" == "1" ]]; then
    echo "==> SKIP_EXT4=1 — not packing rootfs.ext4"; exit 0
fi

echo "==> pack rootfs.ext4 (${ROOTFS_MB} MiB) via mkfs.ext4 -d"
img="${CACHE}/rootfs.ext4"
stage=$(mktemp -d)
sudo tar -C "${stage}" -xf "${CACHE}/image.tar"
truncate -s "${ROOTFS_MB}M" "${img}"
sudo mkfs.ext4 -F -q -d "${stage}" "${img}"
sudo rm -rf "${stage}"
sudo chown "$(id -u):$(id -g)" "${img}"
sha256sum "${img}" | awk '{print $1}' > "${CACHE}/rootfs.sha256"
echo "   rootfs.ext4 sha256: $(cat "${CACHE}/rootfs.sha256")"
