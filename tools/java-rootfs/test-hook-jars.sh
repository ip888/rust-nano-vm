#!/usr/bin/env bash
# Fast shell tests. No Maven installation or Docker daemon required.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/hook-jars.sh"

mvn() { echo "Java version: $java_version, vendor: test"; }
for java_version in 1.8.0 11.0.1 16 invalid; do
    if hook_host_maven; then echo "accepted $java_version" >&2; exit 1; fi
done
for java_version in 17 21.0.5; do
    hook_host_maven
done

work=$(mktemp -d)
trap 'find "$work" -depth -delete' EXIT
reject() {
    if check_hook_jars "$work" 2>/dev/null; then
        echo "accepted invalid hook JAR set" >&2
        exit 1
    fi
}

reject
base="$work/nanovm-fork-hook"
echo starter > "$base-spring-boot-starter-0.0.3.jar"
reject
echo core > "$base-0.0.2.jar"
reject
mv "$base-0.0.2.jar" "$base-0.0.3.jar"
check_hook_jars "$work"
echo stale > "$base-0.0.2.jar"
reject
echo keep > "$work/real-target"
ln -s "$work/missing" "$base-0.0.1.jar"
ln -s "$work/real-target" "$base-spring-boot-starter-0.0.1.jar"
clear_hook_jar_cache "$work"
[[ ! -L "$base-0.0.1.jar" && ! -L "$base-spring-boot-starter-0.0.1.jar" ]]
[[ -s "$work/real-target" && ! -e "$base-0.0.2.jar" ]]
echo "hook JAR checks passed"
