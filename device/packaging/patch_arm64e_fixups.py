#!/usr/bin/env python3
"""Rewrite arm64e chained-fixup auth rebases in __objc_data to plain rebases.

Apple Clang 21 turns on the Objective-C pointer-authentication flags
(`-fptrauth-objc-class-ro`, `-fptrauth-objc-isa`, `-fptrauth-objc-interface-sel`)
for arm64e by default; Swift 6.3, first shipped in Xcode 26.4 (March 2026), is the
first Xcode release to do so.  device/Makefile passes the matching -fno- flags to
a compiler that accepts them.  This script is the fallback for a build whose
compiler still emits signed Objective-C class pointers; a linker using chained
fixups encodes them in __objc_data -- `isa`, and the `class_ro_t *` that libobjc
calls `data()` -- as arm64e `auth_rebase` chained fixups:

    struct dyld_chained_ptr_arm64e_auth_rebase {
        uint64_t target    : 32;   // runtime offset from the image base
        uint64_t diversity : 16;
        uint64_t addrDiv   :  1;
        uint64_t key       :  2;
        uint64_t next      : 11;
        uint64_t bind      :  1;   // 0
        uint64_t auth      :  1;   // 1
    };

iOS 14's dyld does not leave those slots in the form libobjc expects: the
pointer read from `class->data()` still carries the diversity/key bits, so
`readClass()` dereferences it and the process dies.  In SpringBoard the crash
is a respring loop, which reads as "the tweak does not work" rather than as a
bad binary.

The fix is to turn each of those slots into an ordinary rebase:

    struct dyld_chained_ptr_arm64e_rebase {
        uint64_t target : 43;      // image base + runtime offset
        uint64_t high8  :  8;
        uint64_t next   : 11;
        uint64_t bind   :  1;      // 0
        uint64_t auth   :  1;      // 0
    };

Only the arm64e slice is touched; arm64 already uses plain rebases.  The file
must be signed again afterwards: this rewrites bytes covered by the signature.

Usage:
    patch_arm64e_fixups.py FILE [FILE ...]     patch in place
    patch_arm64e_fixups.py --check FILE [...]  exit 1 if any slot remains
    patch_arm64e_fixups.py --status FILE [...] patch in place; exit 0 if
                                               anything changed, 3 if nothing did
"""

import struct
import sys

CPU_TYPE_ARM64 = 0x0100000C
CPU_SUBTYPE_ARM64E = 2

FAT_MAGIC = b"\xca\xfe\xba\xbe"
FAT_MAGIC_64 = b"\xca\xfe\xba\xbf"
MH_MAGIC_64 = b"\xcf\xfa\xed\xfe"

LC_SEGMENT_64 = 0x19
LC_DYLD_CHAINED_FIXUPS = 0x80000034

AUTH_REBASE_TARGET_MASK = 0xFFFFFFFF
REBASE_TARGET_MAX = (1 << 43) - 1
CHAIN_NEXT_SHIFT = 51


def arm64e_slices(data):
    """Yield (offset, size) for every arm64e slice in a fat or thin Mach-O."""
    if data[:4] in (FAT_MAGIC, FAT_MAGIC_64):
        nfat = struct.unpack(">I", data[4:8])[0]
        entry_size = 32 if data[:4] == FAT_MAGIC_64 else 20
        for index in range(nfat):
            entry = 8 + index * entry_size
            cputype, cpusubtype = struct.unpack(">II", data[entry:entry + 8])
            if entry_size == 20:
                offset, size = struct.unpack(">II", data[entry + 8:entry + 16])
            else:
                offset, size = struct.unpack(">QQ", data[entry + 8:entry + 24])
            if cputype == CPU_TYPE_ARM64 and (cpusubtype & 0x00FFFFFF) == CPU_SUBTYPE_ARM64E:
                yield offset, size
        return

    if data[:4] == MH_MAGIC_64:
        cputype, cpusubtype = struct.unpack("<II", data[4:12])
        if cputype == CPU_TYPE_ARM64 and (cpusubtype & 0x00FFFFFF) == CPU_SUBTYPE_ARM64E:
            yield 0, len(data)


def section_table(buf):
    """Return ({section name: (addr, size, file offset)}, __TEXT vmaddr, chained?)."""
    ncmds = struct.unpack_from("<I", buf, 16)[0]
    text_base = None
    sections = {}
    chained = False
    offset = 32
    for _ in range(ncmds):
        cmd, cmdsize = struct.unpack_from("<II", buf, offset)
        if cmd == LC_DYLD_CHAINED_FIXUPS:
            chained = True
        if cmd == LC_SEGMENT_64:
            segname = buf[offset + 8:offset + 24].rstrip(b"\0").decode()
            vmaddr = struct.unpack_from("<Q", buf, offset + 24)[0]
            if segname == "__TEXT" and text_base is None:
                text_base = vmaddr
            nsects = struct.unpack_from("<I", buf, offset + 64)[0]
            sect = offset + 72
            for _ in range(nsects):
                name = buf[sect:sect + 16].rstrip(b"\0").decode()
                addr, size = struct.unpack_from("<QQ", buf, sect + 32)
                fileoff = struct.unpack_from("<I", buf, sect + 48)[0]
                sections[name] = (addr, size, fileoff)
                sect += 80
        offset += cmdsize
    if text_base is None:
        raise ValueError("no __TEXT segment")
    return sections, text_base, chained


def patch_image(buf, check_only):
    """Patch one thin arm64e image in place; return the number of slots found."""
    sections, base, chained = section_table(buf)
    if not chained or "__objc_data" not in sections:
        return 0
    _, size, offset = sections["__objc_data"]

    patched = 0
    for pos in range(offset, offset + size - 7, 8):
        value = struct.unpack_from("<Q", buf, pos)[0]
        auth = (value >> 63) & 1
        bind = (value >> 62) & 1
        if not auth or bind:
            continue
        patched += 1
        if check_only:
            continue
        target = base + (value & AUTH_REBASE_TARGET_MASK)
        if target > REBASE_TARGET_MAX:
            raise ValueError("rebase target 0x%x does not fit in 43 bits" % target)
        chain_next = (value >> CHAIN_NEXT_SHIFT) & 0x7FF
        struct.pack_into("<Q", buf, pos, target | (chain_next << CHAIN_NEXT_SHIFT))
    return patched


def process(path, check_only):
    """Patch or inspect one file; return the number of auth-rebase slots."""
    with open(path, "rb") as handle:
        data = bytearray(handle.read())

    slices = list(arm64e_slices(data))
    if not slices:
        print("%s: no arm64e slice" % path)
        return 0

    total = 0
    for offset, size in slices:
        if (offset, size) == (0, len(data)):
            sub = data
            label = "arm64e"
        else:
            sub = data[offset:offset + size]
            label = "arm64e @0x%x" % offset
        patched = patch_image(sub, check_only)
        total += patched
        if patched and not check_only and sub is not data:
            data[offset:offset + size] = sub
        print("%s [%s]: %d __objc_data auth-rebase%s" %
              (path, label, patched, "" if check_only else " -> rebase"))

    if total and not check_only:
        with open(path, "wb") as handle:
            handle.write(data)
    return total


def main(argv):
    check_only = False
    status_mode = False
    args = argv[1:]
    if args and args[0] == "--check":
        check_only = True
        args = args[1:]
    elif args and args[0] == "--status":
        status_mode = True
        args = args[1:]
    if not args:
        sys.stderr.write(__doc__)
        return 2

    failures = 0
    changed = 0
    for path in args:
        try:
            count = process(path, check_only)
        except (OSError, ValueError, struct.error) as error:
            sys.stderr.write("%s: %s\n" % (path, error))
            failures += 1
            continue
        if check_only and count:
            failures += 1
        changed += count

    if failures:
        if check_only:
            sys.stderr.write("arm64e fixups: %d file(s) still carry __objc_data auth rebases\n"
                             % failures)
        return 1
    if status_mode:
        return 0 if changed else 3
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
