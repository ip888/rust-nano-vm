#!/usr/bin/env bash
# Local trusted x86-64 fixture only. Do not redistribute the runtime.
set -euo pipefail
umask 077
if (( $# < 3 || $# > 4 )); then
    echo "usage: build.sh OUT RUNTIME JDK [--compact|--cds|--poll-10ms]" >&2
    exit 2
fi
here=$(cd "$(dirname "$0")" && pwd)
src=$(cd "$here/../../../.." && pwd)
out=$1; runtime=$2; jdk=$3
compress=()
cds=0
short_poll=0
case "${4-}" in
    "") ;;
    --compact) compress=(--compress=2) ;;
    --cds) cds=1 ;;
    --poll-10ms) short_poll=1 ;;
    *) echo "expected one of --compact, --cds or --poll-10ms" >&2; exit 2 ;;
esac
[[ "$out" = /* && "$runtime" = /* && "$jdk" = /* ]]
mkdir -m 700 "$out"
(cd "$runtime/bin"; sha256sum --strict --quiet -c SHA256SUMS)
cd "$out"
echo "9c2f7c39e0d5b296ce50e563740694b2ebfe4a620415d1b2b848ba47bebceb47  $jdk" | sha256sum -c -
mkdir jdk root
tar --strip-components=1 -xf "$jdk" -C jdk
unset JAVA_TOOL_OPTIONS _JAVA_OPTIONS JDK_JAVA_OPTIONS JDK_JAVAC_OPTIONS
jdk/bin/java -version
jdk/bin/javac -J-Xmx192m -d root/classes "$here/Ledger.java" \
    "$src"/clients/java-fork-hook/src/main/java/app/nanovm/forkhook/*.java
jdk/bin/jlink -J-Xmx256m -J-XX:ActiveProcessorCount=1 --add-modules java.base,java.management,jdk.httpserver \
    "${compress[@]}" --no-header-files --no-man-pages --strip-debug --output root/java
cd root
mkdir bin dev proc tmp run sys nanovm etc lib lib64
cp "$runtime/bin/busybox" nanovm/busybox
cp nanovm/busybox bin/sh
cp "$runtime/bin/nanovm-agent" nanovm/agent
cp "$here/../../guest-clock.sh" nanovm/clock
printf '%s\n' 'root:x:0:0:root:/:/bin/sh' 'nobody:x:65534:65534:nobody:/tmp:/bin/sh' > etc/passwd
printf '%s\n' 'root:x:0:' 'nobody:x:65534:' > etc/group
# Use the same checked-in PID 1, agent and unprivileged app launcher.
sed '/^NANOVM_AGENT_VSOCK=/i\
$BB mkdir /run/nanovm/java\
$BB chown 65534:65534 /run/nanovm/java\
export NANOVM_AGENT_FORK_HOOK_DONE_PATH=/run/nanovm/java/ack
' "$here/../../guest-init.sh" > init
grep -q '^export NANOVM_AGENT_FORK_HOOK_DONE_PATH=' init
cp -L /lib64/ld-linux-x86-64.so.2 lib64/
for so in libc.so.6 libm.so.6 libdl.so.2 libpthread.so.0 libz.so.1 libgcc_s.so.1 libstdc++.so.6 librt.so.1;do
    cp -L "/usr/lib/$so" lib/
done
cat > nanovm/start <<'START'
set -eu
cd /tmp
exec /nanovm/busybox env -i HOME=/tmp LANG=C LD_LIBRARY_PATH=/lib /java/bin/java -Xms16m -Xmx64m -cp /classes Ledger
START
if ((short_poll)); then
    sed -i 's/ Ledger$/ Ledger poll-10ms/' nanovm/start
    grep -q ' Ledger poll-10ms$' nanovm/start
fi
if ((cds)); then
    # Generate the base archive with this exact linked runtime. Require
    # the guest to use it so a fallback cannot mask a broken fixture.
    java/bin/java -Xms16m -Xmx64m -Xshare:dump
    test -s java/lib/server/classes.jsa
    sed -i 's/ -Xms16m / -Xshare:on -Xms16m /' nanovm/start
    grep -q ' -Xshare:on ' nanovm/start
fi
chmod -R a+rX .
chmod 755 init nanovm/clock nanovm/busybox bin/sh
sha256sum lib/* lib64/* java/lib/modules java/lib/server/libjvm.so nanovm/* >../inputs.sha256
if ((cds)); then sha256sum java/lib/server/classes.jsa >>../inputs.sha256; fi
find . -print0 | LC_ALL=C sort -z | cpio --null -o -H newc --owner=0:0 | gzip -n -1 > ../guest.cpio.gz
cd ..
sha256sum guest.cpio.gz
