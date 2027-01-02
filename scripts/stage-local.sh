#!/usr/bin/env bash
# Extend a staged Linux KVM release. The publisher also ships linux-6.12.tar.xz.
set -euo pipefail
export LC_ALL=C
stage=${1:?staged KVM release}
cache=${2:?kernel build cache}
sample=${3:?sample directory}
root="$(cd "$(dirname "$0")/.." && pwd)"
test -x "$stage/guest/nanovm-agent"
(cd "$stage" && sha256sum --check --quiet --strict SHA256SUMS)
kernel="$cache/linux-6.12-oci"
test -s "$kernel/.config"
test -s "$kernel/arch/x86/boot/bzImage"
mkdir "$stage/local" "$stage/sample"
install -m 0644 "$root"/tools/demo/{session,simple,managed,local_setup,smoke,recovery,static_image,binary,admission,dynamic_elf,local_oci}.py \
  "$root"/tools/demo/guest-{init,clock}.sh "$stage/local/"
install -m 0644 "$kernel/arch/x86/boot/bzImage" "$stage/guest/kernel"
install -m 0644 "$kernel/.config" "$stage/guest/kernel.config"
install -m 0644 "$kernel/COPYING" "$kernel/LICENSES/preferred/GPL-2.0" \
  "$kernel/LICENSES/exceptions/Linux-syscall-note" "$stage/guest/"
install -m 0644 "$sample"/{worker,rust.json,fixture.txt} "$stage/sample/"
install -m 0644 "$root/docs/local.md" "$stage/LOCAL.md"
(
  cd "$stage"
  python3 -I -S -B local/session.py --help
  python3 -I -S -B -c 'import sys, pathlib; sys.path.insert(0, "local"); import static_image; static_image.static_elf(pathlib.Path("sample/worker").read_bytes())'
  sha256sum local/* sample/* guest/{kernel,kernel.config,COPYING,GPL-2.0,Linux-syscall-note} LOCAL.md >>SHA256SUMS
  sha256sum --check --strict SHA256SUMS
)
