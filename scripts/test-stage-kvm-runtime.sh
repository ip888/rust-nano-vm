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
