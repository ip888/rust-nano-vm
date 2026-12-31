#!/usr/bin/env bash
# Extend the Linux x86-64 release staging directory. No signing or upload.
set -euo pipefail
export LC_ALL=C
host=${1:?host release directory required}
guest=${2:?musl release directory required}
stage=${3:?staging directory required}
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
[[ -d "$stage" && ! -e "$stage/guest" && ! -e "$stage/tools" && ! -e "$stage/SHA256SUMS" ]] || {
  echo 'expected a fresh Linux stage with only the base release files' >&2
  exit 1
}
check_elf() {
  local path=$1 headers
  [[ -f "$path" && -x "$path" ]] || { echo "missing executable $path" >&2; return 1; }
  headers=$(readelf -hW "$path")
  grep -Eq 'Machine: +Advanced Micro Devices X86-64' <<< "$headers" || {
    echo "expected x86-64 ELF at $path" >&2
    return 1
  }
}
for binary in "$stage/nanovm" "$stage/nanovm-control-plane" \
              "$host/nanovm-vmm-child" "$host/nanovm-jailer" "$guest/nanovm-agent"; do
  check_elf "$binary"
done
# The tiny kernel needs a non-PIE /init. Static PIE also lacks INTERP.
agent_header=$(readelf -hW "$guest/nanovm-agent")
if ! grep -Eq 'Type: +EXEC ' <<< "$agent_header"; then
  echo 'guest agent must be a non-PIE executable (ET_EXEC)' >&2
  exit 1
fi
program_headers=$(readelf -lW "$guest/nanovm-agent")
if grep -qw INTERP <<< "$program_headers"; then
  echo 'guest agent must be statically linked' >&2
  exit 1
fi
mkdir "$stage/guest" "$stage/tools"
mkdir "$stage/tools/kernel"
install -m 0755 "$host/nanovm-vmm-child" "$host/nanovm-jailer" "$stage/"
install -m 0755 "$guest/nanovm-agent" "$stage/guest/"
install -m 0755 "$root/tools/kernel/build-tiny-kernel.sh" "$stage/tools/kernel/"
install -m 0644 "$root"/tools/kernel/*.fragment "$stage/tools/kernel/"
install -m 0644 "$root/docs/signed-releases.md" "$stage/VERIFY.md"
(
  cd "$stage"
  sha256sum nanovm nanovm-control-plane nanovm-jailer nanovm-vmm-child \
    guest/nanovm-agent tools/kernel/* README.md VERIFY.md LICENSE-APACHE LICENSE-MIT > SHA256SUMS
  sha256sum --check --strict SHA256SUMS
)
