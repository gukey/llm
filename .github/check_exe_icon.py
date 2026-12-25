"""Verify a Windows yak.exe embeds the exact multi-size ICO resources.

Run: python .github/check_exe_icon.py target/release/yak.exe assets/yak-icon.ico
Uses only the Python standard library so it works on CI without pefile.
"""

from __future__ import annotations

import hashlib
import struct
import sys
from pathlib import Path


def parse_ico(data: bytes):
    reserved, kind, count = struct.unpack_from("<HHH", data, 0)
    if reserved != 0 or kind != 1 or count == 0:
        raise SystemExit("invalid ICO header")
    entries = []
    for i in range(count):
        w, h, _colors, _res, _planes, _bits, size, offset = struct.unpack_from(
            "<BBBBHHII", data, 6 + i * 16
        )
        payload = data[offset : offset + size]
        entries.append((w or 256, h or 256, payload))
    return entries


class Pe:
    def __init__(self, data: bytes):
        self.data = data
        if data[:2] != b"MZ":
            raise SystemExit("not an MZ executable")
        pe_off = struct.unpack_from("<I", data, 0x3C)[0]
        if data[pe_off : pe_off + 4] != b"PE\0\0":
            raise SystemExit("missing PE signature")
        coff = pe_off + 4
        _machine, nsec, _ts, _sym, _nsym, opt_size, _chars = struct.unpack_from(
            "<HHIIIHH", data, coff
        )
        opt = coff + 20
        magic = struct.unpack_from("<H", data, opt)[0]
        dd_off = opt + (112 if magic == 0x20B else 96)
        self.sections = []
        sec_at = opt + opt_size
        for i in range(nsec):
            at = sec_at + i * 40
            name = data[at : at + 8].rstrip(b"\0").decode("ascii", "replace")
            vsize, vaddr, rsize, rptr = struct.unpack_from("<IIII", data, at + 8)
            self.sections.append((name, vaddr, max(vsize, rsize), rptr))
        rsrc_rva, rsrc_size = struct.unpack_from("<II", data, dd_off + 2 * 8)
        if rsrc_rva == 0 or rsrc_size == 0:
            raise SystemExit("PE has no resource directory")
        self.rsrc_off = self.rva_to_off(rsrc_rva)
        self.rsrc_rva = rsrc_rva

    def rva_to_off(self, rva: int) -> int:
        for _name, vaddr, size, rptr in self.sections:
            if vaddr <= rva < vaddr + size:
                return rptr + (rva - vaddr)
        raise SystemExit(f"RVA {rva:#x} not mapped by any section")

    def read_dir(self, rel: int):
        at = self.rsrc_off + rel
        _c, _ts, _maj, _min, named, ids = struct.unpack_from("<IIHHHH", self.data, at)
        entries = []
        for i in range(named + ids):
            name_or_id, target = struct.unpack_from("<II", self.data, at + 16 + i * 8)
            entries.append((name_or_id, target))
        return entries

    def leaf(self, rel: int) -> bytes:
        at = self.rsrc_off + rel
        rva, size = struct.unpack_from("<II", self.data, at)
        off = self.rva_to_off(rva)
        return self.data[off : off + size]


def main() -> int:
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    exe_path = Path(sys.argv[1])
    ico_path = Path(sys.argv[2])
    ico_entries = parse_ico(ico_path.read_bytes())
    expected = {hashlib.sha256(p).hexdigest() for _, _, p in ico_entries}

    pe = Pe(exe_path.read_bytes())
    root = pe.read_dir(0)
    types = {}
    for name_or_id, target in root:
        if name_or_id & 0x80000000:
            continue
        types[name_or_id] = target
    if 3 not in types or 14 not in types:
        raise SystemExit(f"missing RT_ICON/RT_GROUP_ICON resources: {sorted(types)}")

    icon_payloads = []
    icon_ids = []
    for icon_id, target in pe.read_dir(types[3] & 0x7FFFFFFF):
        lang_dir = pe.read_dir(target & 0x7FFFFFFF)
        for _lang, leaf_target in lang_dir:
            payload = pe.leaf(leaf_target & 0x7FFFFFFF)
            icon_payloads.append(payload)
            icon_ids.append((icon_id, len(payload)))
    got = {hashlib.sha256(p).hexdigest() for p in icon_payloads}
    if got != expected:
        raise SystemExit(
            f"embedded RT_ICON payloads differ from ICO: expected {len(expected)}, got {len(got)}"
        )

    group_entries = pe.read_dir(types[14] & 0x7FFFFFFF)
    if not group_entries:
        raise SystemExit("empty RT_GROUP_ICON")
    lang_dir = pe.read_dir(group_entries[0][1] & 0x7FFFFFFF)
    group = pe.leaf(lang_dir[0][1] & 0x7FFFFFFF)
    reserved, kind, count = struct.unpack_from("<HHH", group, 0)
    if reserved != 0 or kind != 1 or count != len(ico_entries):
        raise SystemExit(
            f"GRPICONDIR mismatch: count={count}, expected={len(ico_entries)}"
        )
    sizes = []
    for i in range(count):
        w, h, _c, _r, _planes, _bits, size, icon_id = struct.unpack_from(
            "<BBBBHHIH", group, 6 + i * 14
        )
        sizes.append((w or 256, h or 256))
        if (icon_id, size) not in icon_ids:
            raise SystemExit(
                f"group entry {i} references missing icon id={icon_id} size={size}"
            )
    print(
        f"icon resources verified: {count} sizes {sorted(sizes)} payloads match ICO"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
