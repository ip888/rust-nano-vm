"""Resolve a narrow trusted ELF profile against pinned guest bytes. Never use ldd."""
import hashlib
import struct

from static_image import MIB, check, elf_headers, file_bytes

LOADER = "ld-linux-x86-64.so.2"
PINS = {
    LOADER: "8642358c60bdf4579911381070c69cc7b1a447809b73d483ce799c4421609d21",
    "libc.so.6": "cc7377e8816cefadbb4ee083f5387f67a4a883d90bc273160842a6ac075af662",
    "libresolv.so.2": "4e4dacbfc4a346b8ec1ac2a5ebed3899a00352824a3b6a703ff695053c7c1078",
    "libgcc_s.so.1": "30c61ab012a4241bed033725a09b61f5fdd3bb7df95ee852d0b096520524c7af",
}


def dependencies(blob):
    headers = elf_headers(blob, dynamic=True)

    def one(tag):
        matches = [h for h in headers if h[0] == tag]
        check(len(matches) == 1, "expected one interpreter and one dynamic table")
        return matches[0][1:]

    def mapped(address, length):
        matches = [start + address - va for tag, start, va, size in headers
                   if tag == 1 and va <= address and address + length <= va + size]
        check(len(matches) == 1, "dynamic data outside a unique file-backed load segment")
        return matches[0]

    pos, _, size = one(3)
    check(blob[pos:pos + size] == b"/lib64/ld-linux-x86-64.so.2\0", "unsupported guest interpreter")
    pos, addr, size = one(2)
    check(0 < size <= 16384 and size % 16 == 0 and mapped(addr, size) == pos,
          "malformed dynamic table")
    strings = {}
    needed = []
    for tag, val in struct.iter_unpack("<QQ", blob[pos:pos + size]):
        if tag == 0:
            break
        if tag == 1:
            needed.append(val)
        if tag in (5, 10):
            check(tag not in strings, "duplicate string metadata")
            strings[tag] = val
        # RPATH, RUNPATH, DEPAUDIT, AUDIT, AUXILIARY, FILTER and NODEFLIB.
        check(tag not in (15, 29, 0x6ffffefb, 0x6ffffefc, 0x7ffffffd, 0x7fffffff)
              and not (tag == 0x6ffffffb and val & 0x800), "unsupported dynamic loader policy")
    else:
        raise ValueError("unterminated dynamic table")
    check(0 < len(needed) <= len(PINS) and 5 in strings and 0 < strings.get(10, 0) <= MIB,
          "missing or oversized dependency metadata")
    base = mapped(strings[5], strings[10])
    result = set()
    for idx in needed:
        check(idx < strings[10], "invalid library offset")
        end = blob.find(b"\0", base + idx, base + strings[10])
        check(base + idx < end <= base + idx + 80, "invalid library name")
        name = blob[base + idx:end].decode("ascii")
        check(name in PINS and name not in result, "unknown or duplicate guest library")
        result.add(name)
    check("libc.so.6" in result, "expected Debian glibc application")
    return result | {LOADER}


def resolve(blob, folder):
    # The pinned libgcc and libresolv each depend on libc and/or this loader.
    libraries = {}
    for name in sorted(dependencies(blob)):
        data = file_bytes(folder / name, 4 * MIB)
        check(hashlib.sha256(data).hexdigest() == PINS[name], f"wrong guest runtime digest for {name}")
        prefix = "lib64/" if name == LOADER else "lib/x86_64-linux-gnu/"
        libraries[prefix + name] = data
    return libraries
