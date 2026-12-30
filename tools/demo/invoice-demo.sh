#!/usr/bin/env bash
# Use the verified runtime from the static QuickStart, never host invoice data.
set -euo pipefail
umask 077
if (( EUID == 0 )) || [[ $# -lt 2 || "$1" != /* || "$2" != /* ]]; then
    echo 'usage as an unprivileged user: invoice-demo.sh /runtime /fresh-directory [--jobs 6] [--workers 1]' >&2
    exit 2
fi
cd "$(dirname "$0")/../.."
bin=$1/bin work=$2
shift 2
(cd "$bin" && sha256sum -c SHA256SUMS)
mkdir -m 700 -- "$work"
"$bin/nanovm" doctor --memory-mib 192 --snapshot-dir "$work"
rustc --edition=2021 --target x86_64-unknown-linux-musl -C relocation-model=static \
    -O tools/demo/apps/invoice/worker.rs -o "$work/worker"
cp tools/demo/apps/invoice/worker.json "$work/"
exec python3 -B tools/demo/invoice.py "$bin" "$work" "$@"
