#!/usr/bin/env bash
# Package a trusted local Linux image. Never run it or unpack it on the host.
set -euo pipefail
umask 077
if [[ $# != 3 || $1 == -* || ! -x $2 || -e $3 || -L $3 ]]; then
    echo 'usage: build-rootfs.sh IMAGE STATIC_AGENT NEW_OUTPUT.cpio.gz' >&2
    exit 2
fi
here="$(cd "$(dirname "$0")" && pwd)"
image="$(docker image inspect --format '{{.Id}}' "$1")"
busybox="$(docker image inspect --format '{{.Id}}' busybox:1.37-musl)"
stage="$(mktemp -d "$(dirname "$3")/.nanovm-pack.XXXXXXXX")"
containers=()
cleanup() {
    local id failed=0
    for id in "${containers[@]}"; do
        docker rm -v "$id" >/dev/null || failed=1
    done
    rm -r -- "$stage"
    if ((failed)); then exit 1; fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM
mkdir -m 755 "$stage/nanovm"
docker image inspect "$image" | python3 "$here/launch.py" >"$stage/nanovm/start"
chmod 644 "$stage/nanovm/start"
install -m 755 "$2" "$stage/nanovm/agent"
install -m 755 "$here/guest-init.sh" "$stage/init"
install -m 755 "$here/guest-clock.sh" "$stage/nanovm/clock"
for ref in "$image" "$busybox"; do
    id="$(docker create --pull=never --network=none --platform linux/amd64 "$ref" nanovm-placeholder)"
    containers+=("$id")
done
docker cp -L "${containers[1]}:/bin/busybox" "$stage/nanovm/busybox"
chmod 755 "$stage/nanovm/busybox"
# Keep archive entries away from host paths. Linux accepts consecutive
# newc archives. The second provides the reserved /init and /nanovm tree.
{
    docker export "${containers[0]}" |
        bsdtar -cf - --format=newc --exclude=init --exclude=nanovm @-
    bsdtar -cf - --format=newc --uid 0 --gid 0 -C "$stage" init nanovm
} | gzip -1n > "$stage/image"
ln -- "$stage/image" "$3"
printf 'image=%s busybox=%s\n' "$image" "$busybox"
sha256sum -- "$2" "$3"
