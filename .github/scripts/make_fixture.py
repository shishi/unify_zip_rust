#!/usr/bin/env python3
"""Create the common determinism fixture ZIP with fixed bytes on every OS.

The same input bytes are used on all five CI targets. Metadata matches
tests/test_acceptance2.rs::t26 (T2024 = 2024-01-02 03:04:06, Unix creator,
explicit external attributes, Stored).
"""
import sys
import zipfile

DATE_TIME = (2024, 1, 2, 3, 4, 6)
DIR_EXTERNAL = (0o40755 << 16) | 0x10
FILE_EXTERNAL = 0o100644 << 16


def add(zf: zipfile.ZipFile, name: str, data: bytes, external: int) -> None:
    info = zipfile.ZipInfo(name, DATE_TIME)
    info.create_system = 3  # Unix
    info.external_attr = external
    info.compress_type = zipfile.ZIP_STORED
    zf.writestr(info, data)


def main() -> None:
    out = sys.argv[1]
    with zipfile.ZipFile(out, "w") as zf:
        add(zf, "dir/", b"", DIR_EXTERNAL)
        add(zf, "dir/a.txt", b"alpha", FILE_EXTERNAL)
        add(zf, "b.bin", b"beta beta beta", FILE_EXTERNAL)


if __name__ == "__main__":
    main()
