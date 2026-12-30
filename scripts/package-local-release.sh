#!/usr/bin/env bash
# Package the local controller together with the exact guest kernel build,
# configuration, unmodified upstream source and build scripts.
set -euo pipefail
stage=${1:?staged host runtime}
version=${2:?release version}
revision=${3:?release commit}
[[ "$revision" =~ ^[0-9a-f]{40}$ && "$version" =~ ^[0-9][0-9A-Za-z.+-]*$ ]]
test "$(git rev-parse HEAD)" = "$revision"
cache=tools/kernel/cache
# This must be a clean checkout, even when the Cargo target cache was restored.
test ! -e "$cache"
unset NANOVM_KERNEL_SKIP_SHA
KERNEL_PROFILE=oci tools/kernel/build-tiny-kernel.sh
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
tools/demo/apps/static/build.sh "$work/sample" rust
scripts/stage-local.sh "$stage" "$cache" "$work/sample"
printf 'version=%s\nrevision=%s\n' "$version" "$revision" >"$stage/BUILD-INFO"
(
  cd "$stage"
  sha256sum BUILD-INFO >>SHA256SUMS
  sha256sum --strict --quiet -c SHA256SUMS
  ./nanovm local --help
  ./nanovm local run --help
)
name=linux-6.12.tar.xz
cp "$cache/$name" "$(dirname "$stage")/$name"
(cd "$(dirname "$stage")" && sha256sum "$name" >"$name.sha256")
