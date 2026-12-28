#!/usr/bin/env bash
# Build the Petclinic Java rootfs, producing two artifacts:
#
#   1. cache/initramfs.cpio.gz  — the shape the KVM backend actually
#      boots today. `vm-kvm` already loads an initramfs at high guest
#      RAM (`load_initrd`) and points the kernel's boot params at it,
#      so no virtio-blk device is needed for the demo. Guest kernel
#      unpacks the cpio into rootfs, execs /sbin/init, and Petclinic
#      launches. MAP_PRIVATE fork of guest RAM automatically captures
#      the whole rootfs into each fork — the shape the fork-many
#      benchmark wants.
#
#   2. cache/rootfs.ext4        — the same content packed as an ext4
#      image. Kept for the eventual virtio-blk story (production-shape
#      disk-backed rootfs, arbitrary size, better fit for stateful
#      workloads). Not used by the current KVM boot path.
#
# Pipeline:
#   1. `fetch.sh cache/`         — pull the Oracle JDK 21 tarball (idempotent).
#   2. `docker buildx build`     — assemble the multi-stage image
#                                   described in `Dockerfile`.
#   3. Export the image filesystem via `docker export`.
#   4. Pack into initramfs.cpio.gz (RAM boot; the demo path).
#   5. Pack the SAME content into rootfs.ext4 (future virtio-blk).
#
# Environment overrides (all optional):
#   PETCLINIC_REF       Git ref/commit to build. Defaults to the Dockerfile
#                       sentinel — pin before release.
#   DEBIAN_DIGEST       Sha256 digest for debian:12-slim. Same story.
#   TEMURIN_DIGEST      Sha256 digest for the Petclinic build image.
#   DOCKER_BIN          Path to docker (defaults to `docker`).
#   ROOTFS_MB           Ext4 size in MiB (default 450).
#   SKIP_EXT4=1         Skip the ext4 pack (needs root for the loopback
#                       mount); useful in CI or non-root environments.
#                       initramfs.cpio.gz always builds — no root needed.
#   SKIP_AGENT_BUILD=1  Skip the `cargo build -p guest-agent` step (step 1b).
#                       Only honour this when `cache/nanovm-agent` is
#                       pre-placed — the script fails loudly otherwise.
#   TARGET_PLATFORM     Docker platform for the build (default
#                       linux/amd64). Oracle JDK ships x86-64 binaries;
#                       on Apple Silicon (M-series) hosts the buildx
#                       default of linux/arm64 would pick a mismatched
#                       base image and `java -Xshare:dump` would fail
#                       with exec-format error, so we pin.
#
# Host prerequisites:
#   - docker + buildx (any host, including Apple Silicon via Docker
#     Desktop's amd64 emulation)
#   - cpio, gzip, find, sudo (only sudo when packing ext4 — set
#     SKIP_EXT4=1 to skip that)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CACHE_DIR="${SCRIPT_DIR}/cache"
IMAGE_TAG="nanovm-java-rootfs:local"
ROOTFS_MB="${ROOTFS_MB:-450}"
SKIP_EXT4="${SKIP_EXT4:-0}"
TARGET_PLATFORM="${TARGET_PLATFORM:-linux/amd64}"

DOCKER_BIN="${DOCKER_BIN:-docker}"

# Sanity-check the host tools upfront so a missing `cpio` fails the
# script here rather than mid-way through the (long) docker build.
for tool in cpio gzip find; do
    if ! command -v "${tool}" >/dev/null 2>&1; then
        echo "✗ required host tool not found: ${tool}" >&2
        echo "  install ${tool} (Linux: apt/yum, macOS: brew install ${tool})" >&2
        exit 2
    fi
done

mkdir -p "${CACHE_DIR}"

# ---- 1. fetch Oracle JDK --------------------------------------------
"${SCRIPT_DIR}/fetch.sh" "${CACHE_DIR}"

# ---- 1b. build nanovm-agent (static musl) ---------------------------
# The agent drives the host-side post-fork reseed over AF_VSOCK. The
# engine's `require_fork_entropy_seal` default refuses a restore
# without an agent on the other end, so the Java rootfs must carry
# one. We build on the host rather than inside the Docker context so
# the Dockerfile stays small and so the workspace doesn't need to be
# copied into the image.
AGENT_TARGET="x86_64-unknown-linux-musl"
WORKSPACE_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
# Honour CARGO_TARGET_DIR if the caller set it; otherwise assume the
# workspace's default target/ layout.
AGENT_TARGET_DIR="${CARGO_TARGET_DIR:-${WORKSPACE_ROOT}/target}"
AGENT_SRC_BIN="${AGENT_TARGET_DIR}/${AGENT_TARGET}/release/nanovm-agent"
# SKIP_AGENT_BUILD=1 means "the caller has already pre-placed
# cache/nanovm-agent": skip the cargo build AND the install from
# AGENT_SRC_BIN. This path is used by the entropy-probe wrapper
# which cannot resolve WORKSPACE_ROOT from inside its temp staging
# dir — it builds the agent against the real workspace root and
# stages the binary directly in cache/nanovm-agent before calling
# this script.
if [[ "${SKIP_AGENT_BUILD:-0}" == "1" ]]; then
    if [[ ! -x "${CACHE_DIR}/nanovm-agent" ]]; then
        echo "✗ SKIP_AGENT_BUILD=1 but ${CACHE_DIR}/nanovm-agent is missing" >&2
        echo "  pre-place the binary there, or unset SKIP_AGENT_BUILD" >&2
        exit 2
    fi
    echo "✓ reusing pre-placed ${CACHE_DIR}/nanovm-agent (SKIP_AGENT_BUILD=1)"
else
    echo "➜ building nanovm-agent (${AGENT_TARGET}, release)"
    (
        cd "${WORKSPACE_ROOT}"
        # `rustup target add` writes under $CARGO_HOME / $RUSTUP_HOME
        # and does not need sudo. A failure here is non-fatal because
        # the target may already be installed; cargo will surface a
        # real "target not found" below anyway.
        rustup target add "${AGENT_TARGET}" >/dev/null 2>&1 || true
        cargo build --manifest-path "${WORKSPACE_ROOT}/Cargo.toml" \
              --release -p guest-agent --target "${AGENT_TARGET}"
    )
    if [[ ! -x "${AGENT_SRC_BIN}" ]]; then
        echo "✗ nanovm-agent binary not found at ${AGENT_SRC_BIN}" >&2
        echo "  cargo build should have produced it. Check the build log above." >&2
        exit 2
    fi
    install -m 0755 "${AGENT_SRC_BIN}" "${CACHE_DIR}/nanovm-agent"
    echo "✓ ${CACHE_DIR}/nanovm-agent ($(du -h "${CACHE_DIR}/nanovm-agent" | awk '{print $1}'))"
fi

# ---- 1c. build java-fork-hook + Spring Boot starter JARs ------------
# These are loaded into the Petclinic JVM at launch through Spring
# Boot's PropertiesLauncher (`-Dloader.path`). The two JARs are
# tiny; all heavy deps (Spring Boot autoconfigure, SLF4J, …) live
# inside the Petclinic fat jar already. Built with the host's Maven
# when there is a working one, otherwise in a Maven container, so the
# demo needs no Java toolchain on the host.
#
# SKIP_JAVA_LIBS_BUILD=1 reuses whatever is already in
# cache/nanovm-libs/ (mirrors SKIP_AGENT_BUILD=1).
JAVA_LIBS_DIR="${CACHE_DIR}/nanovm-libs"
if [[ "${SKIP_JAVA_LIBS_BUILD:-0}" == "1" ]]; then
    if ! ls "${JAVA_LIBS_DIR}"/nanovm-fork-hook-*.jar >/dev/null 2>&1 \
       || ! ls "${JAVA_LIBS_DIR}"/nanovm-fork-hook-spring-boot-starter-*.jar >/dev/null 2>&1; then
        echo "✗ SKIP_JAVA_LIBS_BUILD=1 but ${JAVA_LIBS_DIR}/ is missing JARs" >&2
        echo "  pre-place nanovm-fork-hook-*.jar + starter JAR there, or unset the flag" >&2
        exit 2
    fi
    echo "✓ reusing pre-placed ${JAVA_LIBS_DIR}/ (SKIP_JAVA_LIBS_BUILD=1)"
else
    # `mvn --version` also fails when Maven is present but has no JDK.
    if mvn --version >/dev/null 2>&1; then
        run_mvn() { (cd "${WORKSPACE_ROOT}/clients/$1" && shift && mvn "$@"); }
    else
        MAVEN_IMAGE="${MAVEN_IMAGE:-maven:3.9-eclipse-temurin-21}"
        echo "➜ no working Maven on the host; using ${MAVEN_IMAGE}"
        mkdir -p "${CACHE_DIR}/m2"
        run_mvn() {
            local module="$1"
            shift
            "${DOCKER_BIN}" run --rm --user "$(id -u):$(id -g)" \
                -v "${WORKSPACE_ROOT}/clients:/clients" \
                -v "${CACHE_DIR}/m2:/m2" \
                -w "/clients/${module}" \
                "${MAVEN_IMAGE}" mvn -Duser.home=/tmp -Dmaven.repo.local=/m2 "$@"
        }
    fi
    echo "➜ building nanovm-fork-hook + Spring Boot starter JARs"
    run_mvn java-fork-hook -q -DskipTests install
    run_mvn java-fork-hook-spring-boot-starter -q -DskipTests package
    rm -rf "${JAVA_LIBS_DIR}"
    mkdir -p "${JAVA_LIBS_DIR}"
    # The core library install already put its JAR in the local
    # Maven repo; copy from the module's own target/ for a stable
    # filename (the local repo name is version-dependent).
    cp "${WORKSPACE_ROOT}/clients/java-fork-hook/target/"nanovm-fork-hook-*.jar \
       "${JAVA_LIBS_DIR}/"
    cp "${WORKSPACE_ROOT}/clients/java-fork-hook-spring-boot-starter/target/"nanovm-fork-hook-spring-boot-starter-*.jar \
       "${JAVA_LIBS_DIR}/"
    # Drop source/javadoc JARs — useful at build time, dead weight
    # in the rootfs.
    find "${JAVA_LIBS_DIR}" -name '*-sources.jar' -delete
    find "${JAVA_LIBS_DIR}" -name '*-javadoc.jar' -delete
    echo "✓ ${JAVA_LIBS_DIR}/ ($(ls "${JAVA_LIBS_DIR}" | wc -l) JARs)"
fi

# ---- 2. multi-stage build -------------------------------------------
BUILD_ARGS=()
if [[ -n "${PETCLINIC_REF:-}" ]]; then
    BUILD_ARGS+=("--build-arg" "PETCLINIC_REF=${PETCLINIC_REF}")
fi
if [[ -n "${DEBIAN_DIGEST:-}" ]]; then
    BUILD_ARGS+=("--build-arg" "DEBIAN_DIGEST=${DEBIAN_DIGEST}")
fi
if [[ -n "${TEMURIN_DIGEST:-}" ]]; then
    BUILD_ARGS+=("--build-arg" "TEMURIN_DIGEST=${TEMURIN_DIGEST}")
fi

echo "➜ docker buildx build --platform ${TARGET_PLATFORM} ${IMAGE_TAG}"
"${DOCKER_BIN}" buildx build \
    --platform "${TARGET_PLATFORM}" \
    --load \
    --tag "${IMAGE_TAG}" \
    "${BUILD_ARGS[@]}" \
    -f "${SCRIPT_DIR}/Dockerfile" \
    "${SCRIPT_DIR}"

# ---- 3. export the fs into a scratch dir ----------------------------
STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "${STAGE_DIR}"' EXIT

echo "➜ exporting image filesystem to ${STAGE_DIR}"
CID="$("${DOCKER_BIN}" create "${IMAGE_TAG}")"
"${DOCKER_BIN}" export "${CID}" | tar -x -C "${STAGE_DIR}"
"${DOCKER_BIN}" rm -f "${CID}" > /dev/null

# ---- 4. pack initramfs.cpio.gz --------------------------------------
# The kernel expects the cpio "newc" format (a.k.a. SVR4). Short-option
# form (`-o -H newc`) is what BOTH GNU cpio (Linux) and BSD cpio
# (macOS default) accept — the long options `--create --format=newc
# --quiet` are GNU-only and would break the Apple-Silicon workflow the
# platform matrix promises. `-0` in combination with `find -print0`
# handles whitespace-in-names safely; both cpios accept `-0` short.
# stderr goes to /dev/null to swallow the "N blocks" summary BSD cpio
# always prints; a real failure trips `set -e` via the pipe status
# check below.
OUT_CPIO="${CACHE_DIR}/initramfs.cpio.gz"
echo "➜ packing ${OUT_CPIO}"
rm -f "${OUT_CPIO}"
(
    cd "${STAGE_DIR}"
    set -o pipefail
    find . -print0 \
        | cpio -o -0 -H newc 2>/dev/null \
        | gzip -9 -c > "${OUT_CPIO}"
)
echo "✓ ${OUT_CPIO} ($(du -h "${OUT_CPIO}" | awk '{print $1}'))"

# ---- 5. pack rootfs.ext4 (optional; for the future virtio-blk path) --
if [[ "${SKIP_EXT4}" == "1" ]]; then
    echo "skipping rootfs.ext4 (SKIP_EXT4=1)"
else
    OUT_EXT4="${CACHE_DIR}/rootfs.ext4"
    echo "➜ building ${OUT_EXT4} (${ROOTFS_MB} MiB)"
    rm -f "${OUT_EXT4}"
    truncate -s "${ROOTFS_MB}M" "${OUT_EXT4}"
    mkfs.ext4 -q -F -L nanovm-java "${OUT_EXT4}"

    MNT="$(mktemp -d)"
    sudo mount -o loop "${OUT_EXT4}" "${MNT}"
    sudo cp -a "${STAGE_DIR}"/. "${MNT}"/
    sudo umount "${MNT}"
    rmdir "${MNT}"

    echo "✓ ${OUT_EXT4} ($(du -h "${OUT_EXT4}" | awk '{print $1}'))"
fi

echo
echo "Next: run tools/java-demo/run.sh to boot through the production"
echo "KVM fleet, snapshot the warmed VM, and verify HTTP on each fork."
