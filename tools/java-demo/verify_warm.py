"""Check fork identity and both entropy providers across warm child dumps."""

from pathlib import Path
import re
import sys

PROVIDERS = {"default", "sha1prng"}
SAMPLE = re.compile(r"provider=(default|sha1prng)\s+hex=([0-9a-fA-F]{64})\s*")
CHILD = re.compile(r"fork=(nanovm-fork-[0-9a-f]{32})\s+(.+)")


def records(path, tag):
    marker = "NANOVM_ENTROPY_PROBE"
    with path.open(errors="replace") as stream:
        for line in stream:
            _, found, record = line.partition(marker)
            if not found:
                continue
            if marker in record or not record.startswith(" tag="):
                raise ValueError(f"{path.name} has a malformed probe marker")
            payload = record.removeprefix(" tag=").strip()
            if not (payload.startswith("initial ") or CHILD.fullmatch(payload)):
                raise ValueError(f"{path.name} has a malformed probe tag")
            if payload.startswith(tag):
                yield payload[len(tag):].strip()


def samples(lines):
    result = {}
    for line in lines:
        match = SAMPLE.fullmatch(line)
        if not match or match[1] in result:
            raise ValueError("malformed or duplicate sample")
        result[match[1]] = match[2].lower()
    if set(result) != PROVIDERS:
        raise ValueError("missing provider sample")
    return result


def verify(root, count, golden):
    paths = sorted(root.glob("warm-*.log"))
    if count < 2 or len(paths) != count or {p.name for p in paths} != {
        f"warm-{i}.log" for i in range(count)
    }:
        raise ValueError("expected consecutive child dumps for at least two forks")
    initial = samples(records(golden, "initial ")) if golden else None
    seen_ids = set()
    seen = {name: set() for name in PROVIDERS}
    for path in paths:
        local = list(records(path, "initial "))
        if local or not golden:
            baseline = samples(local)
            if initial is not None and baseline != initial:
                raise ValueError("inconsistent golden samples")
            initial = baseline
        ids = set()
        values = []
        for suffix in records(path, "fork="):
            child = CHILD.fullmatch("fork=" + suffix)
            if not child:
                raise ValueError(f"{path.name} has a malformed fork marker")
            ids.add(child[1])
            values.append(child[2])
        if len(ids) != 1 or ids & seen_ids:
            raise ValueError(f"{path.name} has a missing, repeated or mismatched fork ID")
        seen_ids.update(ids)
        for provider, value in samples(values).items():
            if value == initial[provider] or value in seen[provider]:
                raise ValueError(f"{path.name} repeats a {provider} sample")
            seen[provider].add(value)


if __name__ == "__main__":
    try:
        directory = Path(sys.argv[1])
        source = Path(sys.argv[3]) if sys.argv[3] else directory / "bench.log"
        verify(directory, int(sys.argv[2]), source if sys.argv[3] or source.exists() else None)
    except (ValueError, OSError) as err:
        sys.exit(f"warm verification failed: {err}")
