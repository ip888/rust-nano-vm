#!/usr/bin/env bash
set -euo pipefail
umask 077
if (( EUID == 0 )) || [[ $# -lt 3 || "$2" != /* || "$3" != /* || ( "$1" != go && "$1" != rust ) ]]; then
    echo 'usage as an unprivileged user: static-demo.sh go|rust /runtime /new/demo [--compare]' >&2
    exit 2
fi
cd "$(dirname "$0")/../.."
lang=$1 bin=$2/bin work=$3
shift 3
if [[ $# -gt 1 || ( $# -eq 1 && $1 != --compare ) ]]; then exit 2; fi
(cd "$bin" && sha256sum -c SHA256SUMS)
mkdir -m 700 -- "$work"
"$bin/nanovm" doctor --memory-mib 192 --snapshot-dir "$work"
tools/demo/apps/static/build.sh "$work/input" "$lang"
python3 -B tools/demo/binary.py run "$work/input/$lang.json" "$work/run" \
    --agent "$bin/nanovm-agent" --busybox "$bin/busybox" --kernel "$bin/kernel" \
    --bin-dir "$bin" --demo "$lang" "$@"
if [[ -f "$work/run/trials.json" ]]; then
    "$bin/nanovm" analyze "$work/run/trials.json"
fi
