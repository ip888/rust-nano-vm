#!/nanovm/busybox sh
# Called inside this disposable guest via the authenticated agent exec API.
set -eu
case "${1-}" in ''|*[!0-9]*) exit 2 ;; esac
/nanovm/busybox date -u -s "@$1" >/dev/null
/nanovm/busybox date +%s
: > /run/nanovm/clock-ready
