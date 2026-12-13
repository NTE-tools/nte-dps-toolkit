"""Validate final x64 resource identity without loading the DLL."""
from __future__ import annotations

import ctypes as ct
import os
from pathlib import Path
import struct


def read_version(path: Path, name: str) -> tuple[int, int, int]:
    if os.name != "nt" or path.name.casefold() != name.casefold():
        raise ValueError("unsupported version resource")
    with path.open("rb") as stream:
        head = stream.read(64)
        if len(head) != 64 or head[:2] != b"MZ":
            raise ValueError("missing DOS header")
        stream.seek(int.from_bytes(head[60:], "little"))
        pe = stream.read(26)
        if (len(pe) != 26 or pe[:6] != b"PE\0\0\x64\x86" or pe[24:] != b"\x0b\x02"
                or not int.from_bytes(pe[22:24], "little") & 0x2000):
            raise ValueError("not an x64 DLL")
        count = int.from_bytes(pe[6:8], "little")
        offset = int.from_bytes(pe[20:22], "little")
        if not 1 <= count <= 96 or offset < 112:
            raise ValueError("invalid section table")
        stream.seek(offset - 2, 1)
        length = os.fstat(stream.fileno()).st_size
        for _ in range(count):
            section = stream.read(40)
            if len(section) != 40 or sum(struct.unpack_from("<II", section, 16)) > length:
                raise ValueError("truncated section")
    api = ct.WinDLL("version.dll", winmode=0x800)
    filename = ct.c_wchar_p(str(path.absolute()))
    size = api.GetFileVersionInfoSizeExW(2, filename, None)
    if not 0 < size <= 1024 * 1024:
        raise ValueError("missing version")
    data = ct.create_string_buffer(size)
    if not api.GetFileVersionInfoExW(2, filename, 0, size, data):
        raise ValueError("unreadable version")

    def query(key: str, unit: int) -> bytes:
        addr, length = ct.c_void_p(), ct.c_uint()
        if not api.VerQueryValueW(data, ct.c_wchar_p(key), ct.byref(addr), ct.byref(length)):
            raise ValueError("missing resource field")
        start = (addr.value or 0) - ct.addressof(data)
        end = start + length.value * unit
        if not 0 <= start < end <= size:
            raise ValueError("invalid version field")
        return data[start:end]

    fixed = query("\\", 1)
    if len(fixed) != 52:
        raise ValueError("invalid fixed version")
    magic, _, major, minor = struct.unpack_from("<4I", fixed)
    if magic != 0xFEEF04BD or major >> 16 != 6 or minor & 65535:
        raise ValueError("unsupported ABI or version")
    version = (6, major & 65535, minor >> 16)
    for key, want in (("ProductName", "NTE-UETools"), ("InternalName", name),
                      ("FileVersion", "%d.%d.%d.0" % version)):
        if query("\\StringFileInfo\\040904b0\\" + key, 2) != (want + "\0").encode("utf-16-le"):
            raise ValueError("wrong component identity")
    return version
