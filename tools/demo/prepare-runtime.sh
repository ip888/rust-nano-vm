#!/usr/bin/env bash
# Explicit developer opt-in. Download only two pinned guest packages.
set -euo pipefail
umask 077
[[ $# == 1 && $1 == /* ]] || { echo "usage: $0 /absolute/new/directory" >&2; exit 2; }
mkdir -m 700 -- "$1"
cd "$1"
pool=https://deb.debian.org/debian/pool/main/g
args=(--proto '=https' --max-time 90 --max-filesize 4194304 -fsSL)
curl "${args[@]}" "$pool/glibc/libc6_2.41-12+deb13u5_amd64.deb" -o libc6.deb
curl "${args[@]}" "$pool/gcc-14/libgcc-s1_14.2.0-19_amd64.deb" -o libgcc.deb
sha256sum -c - <<'SUMS'
b59b0625cd1a791375d40dab23a4d5d3d0641e3d0a773501becdc3725b7f99cf  libc6.deb
3c71917b490d1a17aed43196a2787a256ecf060526cdb20216a74bedc061b150  libgcc.deb
SUMS
for lib in ld-linux-x86-64.so.2 libc.so.6 libresolv.so.2 libgcc_s.so.1; do
    pkg=libc6
    if [[ "$lib" == libgcc_s.so.1 ]]; then pkg=libgcc; fi
    bsdtar xOf "$pkg.deb" 'data.tar.*' | bsdtar xOf - "./usr/lib/x86_64-linux-gnu/$lib" >"$lib"
done
