#!/usr/bin/env bash
# Compile only the two repository examples. The packer consumes no source tree.
set -euo pipefail
[[ "$1" == /* ]] || { echo "use an absolute new directory" >&2; exit 2; }
cd "$(dirname "$0")"
mkdir -m 700 -- "$1"
case "$2" in
    go) CGO_ENABLED=0 GOARCH=amd64 GOOS=linux go build -p 1 -trimpath -o "$1/service" service.go ;;
    rust) rustc --edition=2021 --target x86_64-unknown-linux-musl -C relocation-model=static -O worker.rs -o "$1/worker" ;;
    *) echo 'choose go or rust' >&2; exit 2 ;;
esac
cp "$2.json" fixture.txt "$1/"
