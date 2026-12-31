#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
stage="$work/stage"
mkdir "$stage"
cp README.md LICENSE-APACHE LICENSE-MIT "$stage"
for file in nanovm nanovm-control-plane; do
  cp /bin/true "$stage/$file"
done
cp /bin/true "$work/nanovm-jailer"
printf 'int main(void) { return 0; }\n' | cc -static -no-pie -x c - -o "$work/nanovm-agent"
package() { scripts/stage-kvm-runtime.sh "$work" "$work" "$stage"; }
if package; then echo "accepted missing worker" >&2; exit 1; fi
cp /bin/true "$work/nanovm-vmm-child"
mv "$work/nanovm-agent" "$work/static"
printf 'int main(void) { return 0; }\n' | cc -static-pie -x c - -o "$work/nanovm-agent"
if package; then echo "accepted static PIE" >&2; exit 1; fi
printf 'int main(void) { return 0; }\n' | cc -no-pie -x c - -o "$work/nanovm-agent"
if package; then echo "accepted dynamic guest" >&2; exit 1; fi
mv "$work/static" "$work/nanovm-agent"
package
test -x "$stage/guest/nanovm-agent"
test -x "$stage/tools/kernel/build-tiny-kernel.sh"
printf 'modified' >> "$stage/nanovm-jailer"
if (cd "$stage" && sha256sum --check --quiet --strict SHA256SUMS); then
  echo "checksum missed a modified jailer" >&2
  exit 1
fi

# Exercise the same staging script as the x86-64 release. These are test
# fixtures only. No guest kernel, host runtime or KVM is executed here.
test -x scripts/package-local-release.sh
bash -n scripts/package-local-release.sh
cp /bin/true "$stage/nanovm-jailer"
kernel="$work/cache/linux-6.12-oci"
mkdir -p "$kernel"/{arch/x86/boot,LICENSES/preferred,LICENSES/exceptions} "$work/sample"
echo fixture >"$kernel/arch/x86/boot/bzImage"
echo fixture >"$kernel/.config"
touch "$kernel"/{COPYING,LICENSES/preferred/GPL-2.0,LICENSES/exceptions/Linux-syscall-note}
cp tools/demo/apps/static/{rust.json,fixture.txt} "$work/sample/"
cp "$work/nanovm-agent" "$work/sample/worker"
scripts/stage-local.sh "$stage" "$work/cache" "$work/sample"
test -f "$stage/LOCAL.md"
test -s "$stage/guest/kernel"
test -f "$stage/sample/worker"
(cd "$stage"; python3 -I -S -B local/session.py run --help | grep -q -- '--workers')
for file in guest/kernel sample/worker local/session.py; do
  cp "$stage/$file" "$work/backup"
  printf 'changed' >>"$stage/$file"
  if (cd "$stage" && sha256sum --check --quiet --strict SHA256SUMS); then
    echo "missed tampered $file" >&2
    exit 1
  fi
  mv "$work/backup" "$stage/$file"
done
