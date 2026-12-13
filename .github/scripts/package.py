#!/usr/bin/env python3
"""Verify a built binary's real format/architecture and package artifacts.

Usage:
  package.py verify <binary> <kind>   kind: pe-x86_64 | pe-aarch64 |
        elf-x86_64 | elf-aarch64 | macho-aarch64
  package.py pack <binary> <artifact-id> <out-zip> <files...>
        Include the binary in the file list. Each file is stored by basename.
"""
import os
import stat
import struct
import sys
import zipfile


def fail(msg: str) -> None:
    print(f"ERROR: {msg}", file=sys.stderr)
    sys.exit(1)


def check_pe(data: bytes, want_machine: int, label: str) -> None:
    if data[:2] != b"MZ":
        fail(f"{label}: not a PE file (no MZ header)")
    pe_off = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe_off:pe_off + 4] != b"PE\x00\x00":
        fail(f"{label}: PE signature not found")
    machine = struct.unpack_from("<H", data, pe_off + 4)[0]
    if machine != want_machine:
        fail(f"{label}: PE machine 0x{machine:04x} != expected 0x{want_machine:04x}")
    imports = pe_imports(data, pe_off, label)
    print(f"{label}: PE imports: {', '.join(sorted(imports))}")
    mingw = [n for n in imports if n.lower().startswith(("libgcc", "libstdc++", "libwinpthread"))]
    if mingw:
        fail(f"{label}: binary depends on MinGW runtime DLLs: {mingw}")


def pe_imports(data: bytes, pe_off: int, label: str) -> list[str]:
    """Parse the PE import directory and return imported DLL names."""
    num_sections = struct.unpack_from("<H", data, pe_off + 6)[0]
    opt_size = struct.unpack_from("<H", data, pe_off + 20)[0]
    opt = pe_off + 24
    magic = struct.unpack_from("<H", data, opt)[0]
    dd_base = opt + (112 if magic == 0x20B else 96)  # PE32+ vs PE32
    import_rva, _import_size = struct.unpack_from("<II", data, dd_base + 8)
    section_base = opt + opt_size
    sections = []
    for i in range(num_sections):
        base = section_base + i * 40
        vsize, vaddr, raw_size, raw_ptr = struct.unpack_from("<IIII", data, base + 8)
        sections.append((vaddr, max(vsize, raw_size), raw_ptr))

    def rva_to_off(rva: int) -> int:
        for vaddr, span, raw_ptr in sections:
            if vaddr <= rva < vaddr + span:
                return raw_ptr + (rva - vaddr)
        fail(f"{label}: import RVA 0x{rva:x} not in any section")
        return 0

    names = []
    desc = rva_to_off(import_rva)
    while True:
        name_rva = struct.unpack_from("<I", data, desc + 12)[0]
        if name_rva == 0:
            break
        off = rva_to_off(name_rva)
        end = data.index(b"\x00", off)
        names.append(data[off:end].decode("ascii", "replace"))
        desc += 20
    return names


def check_elf(data: bytes, want_machine: int, label: str) -> None:
    if data[:4] != b"\x7fELF":
        fail(f"{label}: not an ELF file")
    machine = struct.unpack_from("<H", data, 18)[0]
    if machine != want_machine:
        fail(f"{label}: ELF machine {machine} != expected {want_machine}")


def check_macho(data: bytes, label: str) -> None:
    # Thin 64-bit Mach-O (little-endian magic bytes cf fa ed fe), CPU arm64.
    if len(data) < 8 or data[:4] not in (b"\xcf\xfa\xed\xfe", b"\xfe\xed\xfa\xcf"):
        fail(f"{label}: not a Mach-O file")
    cpu = struct.unpack_from("<I", data, 4)[0]
    cpu_sub = struct.unpack_from("<I", data, 8)[0]
    if cpu != 0x0100000C:  # CPU_TYPE_ARM64
        fail(f"{label}: Mach-O CPU type 0x{cpu:x} is not ARM64")
    if cpu_sub & 0x00FFFFFF != 0:
        # subtype low 24 bits should be CPU_SUBTYPE_ARM64_ALL (0)
        fail(f"{label}: unexpected Mach-O ARM64 subtype {cpu_sub}")


def verify(binary: str, kind: str) -> None:
    with open(binary, "rb") as f:
        data = f.read()
    checks = {
        "pe-x86_64": lambda: check_pe(data, 0x8664, kind),
        "pe-aarch64": lambda: check_pe(data, 0xAA64, kind),
        "elf-x86_64": lambda: check_elf(data, 62, kind),
        "elf-aarch64": lambda: check_elf(data, 183, kind),
        "macho-aarch64": lambda: check_macho(data, kind),
    }
    if kind not in checks:
        fail(f"unknown kind {kind}")
    checks[kind]()
    print(f"OK: {binary} matches expected format {kind}")


def pack(binary: str, artifact_id: str, out_zip: str, files: list[str]) -> None:
    with zipfile.ZipFile(out_zip, "w", zipfile.ZIP_DEFLATED) as zf:
        for path in files:
            arcname = os.path.basename(path)
            info = zipfile.ZipInfo.from_file(path, arcname)
            info.create_system = 3  # preserve Unix mode in the zip
            st = os.stat(path)
            mode = stat.S_IMODE(st.st_mode)
            if os.path.basename(path) == os.path.basename(binary):
                mode |= 0o111  # ensure executable bit is recorded
            info.external_attr = (mode | stat.S_IFREG) << 16
            with open(path, "rb") as f:
                zf.writestr(info, f.read())
    print(f"OK: wrote {out_zip} for {artifact_id}")


def main() -> None:
    if len(sys.argv) < 2:
        fail("usage: package.py verify|pack ...")
    cmd = sys.argv[1]
    if cmd == "verify":
        verify(sys.argv[2], sys.argv[3])
    elif cmd == "pack":
        binary, artifact_id, out_zip = sys.argv[2], sys.argv[3], sys.argv[4]
        pack(binary, artifact_id, out_zip, sys.argv[5:])
    else:
        fail(f"unknown command {cmd}")


if __name__ == "__main__":
    main()
