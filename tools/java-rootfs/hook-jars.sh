#!/usr/bin/env bash
# Shared by the reference guest and the entropy probe.
hook_host_maven() {
    local info
    info=$(mvn --version 2>/dev/null) || return 1
    # Maven can use a different JDK than the java on PATH.
    [[ "$info" =~ Java[[:space:]]version:[[:space:]]*([0-9]+) ]] &&
        (( BASH_REMATCH[1] >= 17 ))
}

check_hook_jars() (
    shopt -s nullglob dotglob
    local dir=$1 core version
    local jars=("$dir"/*.jar)
    if (( ${#jars[@]} == 2 )); then
        for core in "${jars[@]}"; do
            if [[ -f "$core" && -s "$core" && ${core##*/} =~ ^nanovm-fork-hook-([0-9][A-Za-z0-9._+-]*)[.]jar$ ]]; then
                version=${BASH_REMATCH[1]}
                [[ -s "$dir/nanovm-fork-hook-spring-boot-starter-$version.jar" ]] && return 0
            fi
        done
    fi
    echo "Expected exactly one matching core and starter JAR pair in $dir" >&2
    return 2
)

clear_hook_jar_cache() {
    # Maven clean can leave dangling links to previous module outputs.
    # Unlink the entries themselves without following their targets.
    find "$1" -maxdepth 1 \( -type f -o -type l \) -name '*.jar' -delete
}

# Call in a subshell so run_mvn and the build environment stay local.
build_hook_jars() (
    set -euo pipefail
    local WORKSPACE_ROOT=$1 CACHE_DIR=$2
    local DOCKER_BIN=${DOCKER_BIN:-docker}
    local dir="$CACHE_DIR/nanovm-libs"
    if hook_host_maven; then
        run_mvn() { (cd "${WORKSPACE_ROOT}/clients/$1" && shift && mvn "$@"); }
    else
        MAVEN_IMAGE="${MAVEN_IMAGE:-maven:3.9-eclipse-temurin-21}"
        echo "➜ host Maven needs Java 17 or newer; using ${MAVEN_IMAGE}"
        mkdir -p "${CACHE_DIR}/m2"
        run_mvn() {
            local module="$1"
            shift
            "${DOCKER_BIN}" run --rm --user "$(id -u):$(id -g)" \
                -v "${WORKSPACE_ROOT}/clients:/clients" \
                -v "${CACHE_DIR}/m2:/m2" \
                -w "/clients/${module}" \
                "${MAVEN_IMAGE}" mvn -Duser.home=/tmp -Dmaven.repo.local=/m2 "$@"
        }
    fi
    echo "➜ building nanovm-fork-hook + Spring Boot starter JARs"
    run_mvn java-fork-hook -q -DskipTests clean install
    run_mvn java-fork-hook-spring-boot-starter -q -DskipTests clean package
    # Both module targets were cleaned above. Never mix versions from an
    # earlier checkout or the cache copied into the probe build context.
    mkdir -p "$dir"
    clear_hook_jar_cache "$dir"
    cp "$WORKSPACE_ROOT/clients/java-fork-hook/target/"nanovm-fork-hook-*.jar \
       "$WORKSPACE_ROOT/clients/java-fork-hook-spring-boot-starter/target/"nanovm-fork-hook-spring-boot-starter-*.jar "$dir/"
    find "$dir" -maxdepth 1 -type f \( -name '*-sources.jar' -o -name '*-javadoc.jar' \) -delete
    check_hook_jars "$dir"
)
