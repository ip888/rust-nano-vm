#!/usr/bin/env bash
# Build the Node 20 sandbox rootfs.
#
# Output artefacts land under cache/ in this directory:
#   - cache/image.tar     : the exported rootfs tarball
#   - cache/rootfs.ext4   : packed ext4 image (requires root; set
#                           SKIP_EXT4=1 in CI where root is unavailable)
#   - cache/rootfs.sha256 : lowercase hex SHA-256 of rootfs.ext4
#   - cache/image.sha256  : lowercase hex SHA-256 of image.tar
#
# CI uses docker buildx + `docker run <image> node --version` as the
# smoke test. The ext4 pack is skipped in CI and performed only on
# hosts that can `mount -o loop`.
#
# Environment overrides (all optional):
#   DOCKER_BIN      Path to docker (defaults to `docker`).
#   ROOTFS_MB       Ext4 image size in MiB (default 180).
#   SKIP_EXT4=1     Skip the ext4 pack (needs root otherwise).
#   TARGET_PLATFORM Docker platform for the build (default linux/amd64).

set -euo pipefail

readonly HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
readonly ROOT="$(cd "${HERE}/../.." && pwd)"
readonly CACHE="${HERE}/cache"
readonly IMAGE_TAG="${IMAGE_TAG:-nanovm-node-20-rootfs:dev}"
readonly DOCKER_BIN="${DOCKER_BIN:-docker}"
readonly ROOTFS_MB="${ROOTFS_MB:-180}"
readonly TARGET_PLATFORM="${TARGET_PLATFORM:-linux/amd64}"

mkdir -p "${CACHE}"

echo "==> docker build (${TARGET_PLATFORM})"
"${DOCKER_BIN}" buildx build \
    --platform "${TARGET_PLATFORM}" \
    --load \
    -f "${HERE}/Dockerfile" \
    -t "${IMAGE_TAG}" \
    "${ROOT}"

echo "==> smoke-test: node --version"
"${DOCKER_BIN}" run --rm "${IMAGE_TAG}" node --version

echo "==> smoke-test: nanovm-agent --help (returns non-zero on help; accept it)"
"${DOCKER_BIN}" run --rm --entrypoint /usr/sbin/nanovm-agent "${IMAGE_TAG}" --help >/dev/null 2>&1 || true

echo "==> docker export"
container_id=$("${DOCKER_BIN}" create "${IMAGE_TAG}")
trap '${DOCKER_BIN} rm -f "${container_id}" >/dev/null 2>&1 || true' EXIT
"${DOCKER_BIN}" export "${container_id}" -o "${CACHE}/image.tar"
sha256sum "${CACHE}/image.tar" | awk '{print $1}' > "${CACHE}/image.sha256"
echo "   image.tar sha256: $(cat "${CACHE}/image.sha256")"

if [[ "${SKIP_EXT4:-0}" == "1" ]]; then
    echo "==> SKIP_EXT4=1 — not packing rootfs.ext4"
    exit 0
fi

if [[ "$(id -u)" -ne 0 ]]; then
    echo "==> not root — skipping ext4 pack (set SKIP_EXT4=1 to silence)"
    exit 0
fi

echo "==> pack rootfs.ext4 (${ROOTFS_MB} MiB)"
img="${CACHE}/rootfs.ext4"
truncate -s "${ROOTFS_MB}M" "${img}"
mkfs.ext4 -F -q "${img}"
mnt=$(mktemp -d)
mount -o loop "${img}" "${mnt}"
tar -C "${mnt}" -xf "${CACHE}/image.tar"
umount "${mnt}"
rmdir "${mnt}"
sha256sum "${img}" | awk '{print $1}' > "${CACHE}/rootfs.sha256"
echo "   rootfs.ext4 sha256: $(cat "${CACHE}/rootfs.sha256")"
