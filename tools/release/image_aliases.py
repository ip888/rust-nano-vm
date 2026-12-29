"""Promote signed image digests while holding the docker workflow's channel lock."""

import hashlib
import os
import re
import subprocess

MAIN = "refs/heads/main"
# Build metadata is valid on stable releases and does not affect precedence.
NUMBER = r"(0|[1-9][0-9]*)"
CORE = rf"refs/tags/v{NUMBER}\.{NUMBER}\.{NUMBER}"
BUILD = r"(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?"
PRE_ID = r"(?:0|[1-9][0-9]*|[0-9A-Za-z-]*[A-Za-z-][0-9A-Za-z-]*)"
STABLE = re.compile(CORE + BUILD)
RELEASE = re.compile(CORE + rf"(?:-{PRE_ID}(?:\.{PRE_ID})*)?" + BUILD)


def release_tag(ref):
    # SemVer's normalized version drops build metadata. Docker disallows
    # '+', but '_' cannot occur in SemVer, so the mapping is reversible.
    if not RELEASE.fullmatch(ref):
        raise ValueError("expected a v-prefixed SemVer release")
    tag = ref.removeprefix("refs/tags/v").replace("+", "_")
    if len(tag) > 128:
        raise ValueError("release exceeds the Docker tag length limit")
    return tag


def aliases(ref, sha, refs):
    # Annotated tags point at a tag object. Compare its peeled commit with HEAD.
    if refs.get(ref + "^{}", refs.get(ref)) != sha:
        return []
    if ref == MAIN:
        return ["main", "edge"]
    match = STABLE.fullmatch(ref)
    if not match:
        return []
    version = tuple(map(int, match.groups()))
    versions = [
        tuple(map(int, tag.groups()))
        for name in refs
        if (tag := STABLE.fullmatch(name))
    ]
    # Two stable tags can differ only in build metadata. Neither has
    # higher precedence, so leave both channels alone on any rerun.
    if versions.count(version) != 1:
        return []
    result = []
    if version == max(v for v in versions if v[:2] == version[:2]):
        result.append(f"{version[0]}.{version[1]}")
    if version == max(versions):
        result.append("latest")
    return result


def verify_aliases(images, tags):
    # Signatures and attestations are bound to the digest. An extra index
    # or a stale tag must fail the workflow even if the copy command exits 0.
    for image, digest in images.items():
        for tag in tags:
            ref = f"{image}:{tag}"
            manifest = subprocess.check_output(
                ["docker", "buildx", "imagetools", "inspect", ref, "--raw"], timeout=60
            )
            if "sha256:" + hashlib.sha256(manifest).hexdigest() != digest:
                raise RuntimeError(f"{ref} did not resolve to the signed digest")


def promote(images, tags):
    if not tags:
        print("No current moving aliases for this commit")
        return
    for digest in images.values():
        if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
            raise ValueError("missing or invalid build digest")
    for image, digest in images.items():
        # Preserve the signed digest even for a single-platform manifest.
        command = ["docker", "buildx", "imagetools", "create", "--prefer-index=false"]
        for tag in tags:
            command.extend(["--tag", f"{image}:{tag}"])
        subprocess.run([*command, f"{image}@{digest}"], check=True)
    verify_aliases(images, tags)


if __name__ == "__main__":
    output = subprocess.check_output(
        ["git", "ls-remote", "origin", MAIN, "refs/tags/v*"], text=True, timeout=60
    )
    remote = {}
    for line in output.splitlines():
        oid, name = line.split("\t")
        remote[name] = oid
    if MAIN not in remote:
        raise RuntimeError("incomplete remote ref listing")
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    base = os.environ["IMAGE"]
    promote(
        {base: os.environ["MOCK_DIGEST"], base + "-kvm": os.environ["KVM_DIGEST"]},
        aliases(os.environ["GITHUB_REF"], commit, remote),
    )
