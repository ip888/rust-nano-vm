#!/usr/bin/env bash
# Build an entropy-probe initramfs for the real-KVM G4 verification
# procedure (see docs/java-fork-entropy-verify.md). Reuses
# tools/java-rootfs/ as the base — same JDK, same init.sh, same
# warmup.sh — but swaps the Petclinic jar for the pre-built probe
# fat-jar you give it. The probe's embedded Tomcat listens on :8080
# so the unchanged warmup.sh sees the TCP socket open and
# /actuator/health respond 200, exactly as it does against Petclinic.
#
# Usage:
#   tools/java-rootfs-entropy-probe.sh <path-to-nanovm-entropy-probe.jar>
#
# The jar is the artifact uploaded by the Java 17 SDK CI job as
# `nanovm-entropy-probe-jar`; `gh run download` grabs it without a
# JDK on the machine running this script. The procedure in the
# verification doc shows the one-liner.
#
# Output: tools/java-rootfs/cache-entropy-probe/initramfs.cpio.gz

set -euo pipefail

if [[ $# -lt 1 ]]; then
    echo "usage: $0 <path-to-nanovm-entropy-probe.jar>" >&2
    exit 2
fi

PROBE_JAR_IN="$1"
if [[ ! -f "$PROBE_JAR_IN" ]]; then
    echo "✗ probe jar not found: $PROBE_JAR_IN" >&2
    exit 2
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BASE_DIR="${SCRIPT_DIR}/java-rootfs"
WORKSPACE_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "${WORK_DIR}"' EXIT

# Build nanovm-agent against the REAL workspace root here, BEFORE
# we copy the rootfs tree into WORK_DIR. The copied build.sh would
# resolve WORKSPACE_ROOT from its own location inside /tmp/tmp.XXXX
# and `cargo build` would fail with "no Cargo.toml at /". Building
# it here, then handing build.sh a pre-placed cache/nanovm-agent
# with SKIP_AGENT_BUILD=1, keeps the probe rootfs on the same safe
# path as the production rootfs (PR 431).
AGENT_TARGET="x86_64-unknown-linux-musl"
AGENT_TARGET_DIR="${CARGO_TARGET_DIR:-${WORKSPACE_ROOT}/target}"
AGENT_BIN="${AGENT_TARGET_DIR}/${AGENT_TARGET}/release/nanovm-agent"
echo "➜ [probe] building nanovm-agent (${AGENT_TARGET}, release)"
(
    cd "${WORKSPACE_ROOT}"
    rustup target add "${AGENT_TARGET}" >/dev/null 2>&1 || true
    cargo build --release -p guest-agent --target "${AGENT_TARGET}"
)
if [[ ! -x "${AGENT_BIN}" ]]; then
    echo "✗ nanovm-agent binary not found at ${AGENT_BIN}" >&2
    exit 2
fi

# Build the nanovm-fork-hook + Spring Boot starter JARs against the
# REAL workspace root, for the same reason we pre-built the agent:
# build.sh's copy inside WORK_DIR resolves WORKSPACE_ROOT from its
# own location in /tmp/tmp.XXXX, where no Maven module lives.
# Pre-placing cache/nanovm-libs with SKIP_JAVA_LIBS_BUILD=1 keeps the
# probe rootfs on the same path as the production rootfs.
LIBS_STAGE="$(mktemp -d)"
trap 'rm -rf "${WORK_DIR}" "${LIBS_STAGE}"' EXIT
echo "➜ [probe] building nanovm-fork-hook + Spring Boot starter JARs"
(
    cd "${WORKSPACE_ROOT}/clients/java-fork-hook"
    mvn -q -DskipTests install
)
(
    cd "${WORKSPACE_ROOT}/clients/java-fork-hook-spring-boot-starter"
    mvn -q -DskipTests package
)
cp "${WORKSPACE_ROOT}/clients/java-fork-hook/target/"nanovm-fork-hook-*.jar \
   "${LIBS_STAGE}/"
cp "${WORKSPACE_ROOT}/clients/java-fork-hook-spring-boot-starter/target/"nanovm-fork-hook-spring-boot-starter-*.jar \
   "${LIBS_STAGE}/"
find "${LIBS_STAGE}" -name '*-sources.jar' -delete
find "${LIBS_STAGE}" -name '*-javadoc.jar' -delete

echo "➜ staging entropy-probe build in ${WORK_DIR}"
cp -R "${BASE_DIR}/." "${WORK_DIR}/"
# Hand the pre-built agent to the copied build.sh, which will keep
# its hands off step 1b because of SKIP_AGENT_BUILD below.
mkdir -p "${WORK_DIR}/cache"
install -m 0755 "${AGENT_BIN}" "${WORK_DIR}/cache/nanovm-agent"
# Stage the java-fork-hook JARs in the probe's build context so the
# copied Dockerfile's `COPY cache/nanovm-libs /opt/nanovm-libs` has
# content, and the copied build.sh's java-libs step is skipped.
mkdir -p "${WORK_DIR}/cache/nanovm-libs"
cp "${LIBS_STAGE}"/*.jar "${WORK_DIR}/cache/nanovm-libs/"
# Drop the probe jar into the build context under the name the
# generated Dockerfile expects.
cp "${PROBE_JAR_IN}" "${WORK_DIR}/app.jar"

# Replace the petclinic-builder stage with a direct COPY of the
# jar you just supplied. Everything else — jdk-extract, the final
# stage, warmup.sh — stays identical to tools/java-rootfs/, so the
# G4 verification path exercises the same userspace shape the
# Petclinic demo does. init.sh gets one targeted rewrite below so
# the probe's `System.out.println` lines reach the host serial.
python3 -I - "${WORK_DIR}/Dockerfile" "${WORK_DIR}/init.sh" <<'PY'
import pathlib
import re
import sys

dockerfile = pathlib.Path(sys.argv[1])
initsh = pathlib.Path(sys.argv[2])

# --- Dockerfile: drop the petclinic-builder stage ---------------------
src = dockerfile.read_text()
src = re.sub(
    r"# ---- stage 1: build the Petclinic jar.*?(?=# ---- stage 2)",
    "# ---- stage 1 skipped (probe jar supplied) ---------------------------\n\n",
    src,
    flags=re.DOTALL,
)
src = re.sub(
    r"COPY --from=petclinic-builder\s+/petclinic\.jar\s+/opt/petclinic\.jar",
    "COPY app.jar /opt/petclinic.jar",
    src,
)
dockerfile.write_text(src)

# --- init.sh: route the JVM's stdout/stderr to /dev/kmsg --------------
# The default rootfs sends JVM stdout/stderr to /tmp/petclinic.log
# inside the guest so Petclinic's chatty log doesn't drown the host
# serial. The entropy probe uses `System.out.println` for its tag=
# markers, so we need those lines on the host. Rewrite just this one
# redirect; init.sh and warmup.sh are otherwise unchanged. kmsg is
# already how the agent and `[init]` lines reach the host serial.
init_src = initsh.read_text()
patched, n = re.subn(
    r"> /tmp/petclinic\.log 2>&1 &",
    "> /dev/kmsg 2>&1 &",
    init_src,
)
if n != 1:
    raise SystemExit(
        f"entropy-probe wrapper: expected exactly one JVM redirect in init.sh, found {n}. "
        "tools/java-rootfs/init.sh has changed shape; update this rewrite."
    )
# The `cat /tmp/petclinic.log` in the JVM-death diagnostic no longer
# has a log to show; leave it (harmless cat of a missing file, guarded
# by `|| echo …`).
initsh.write_text(patched)
PY

# Keep the build cache dir separate so a Petclinic cache still works
# alongside this.
export SKIP_EXT4="${SKIP_EXT4:-1}"
# Agent is already staged; skip the cargo build that build.sh would
# otherwise try from inside /tmp/tmp.XXXX (where no Cargo.toml lives).
export SKIP_AGENT_BUILD=1
export SKIP_JAVA_LIBS_BUILD=1
mkdir -p "${BASE_DIR}/cache-entropy-probe"
pushd "${WORK_DIR}" > /dev/null
./build.sh
# The generated artefact lands in ./cache; move it to the dedicated
# per-probe cache under the repo so multiple runs don't collide.
mv cache/initramfs.cpio.gz "${BASE_DIR}/cache-entropy-probe/initramfs.cpio.gz"
popd > /dev/null

echo
echo "✓ entropy-probe initramfs ready:"
echo "    ${BASE_DIR}/cache-entropy-probe/initramfs.cpio.gz"
